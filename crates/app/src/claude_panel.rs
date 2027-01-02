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
//! `WS_CODEX_CLI` does the same for `codex`, `WS_COPILOT_CLI` for `copilot`, and so on.

#[path = "claude_panel/agents.rs"]
mod agents;
#[path = "claude_panel/complete.rs"]
mod complete;
#[cfg(target_os = "macos")]
#[path = "claude_panel/dictate.rs"]
mod dictate;
#[path = "claude_panel/logic.rs"]
pub(crate) mod logic;
#[path = "claude_panel/motion.rs"]
pub(crate) mod motion;
#[path = "claude_panel/history.rs"]
mod history;
#[path = "claude_panel/questions.rs"]
mod questions;
#[path = "claude_panel/render.rs"]
mod render;
#[path = "claude_panel/session.rs"]
mod session;
#[path = "claude_panel/text_menu.rs"]
mod text_menu;
#[path = "claude_panel/todos.rs"]
mod todos;
#[path = "claude_panel/tokens.rs"]
mod tokens;
#[path = "claude_panel/transcript.rs"]
mod transcript;

#[path = "claude_panel/undo.rs"]
mod undo;

pub use logic::sound_for_turn;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::base::SelectableText;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::{
    h_flex,
    input::{self, InputEvent, Textarea, TextareaState},
    menu::{DropdownMenu, PopupMenuItem},
    popover::Popover,
    scroll::ScrollableElement as _,
    text::{TextView, TextViewState},
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use tandom_core::api::{
    self, AgentOutcome, ClaudeEvent, ClaudeOptions, ClaudeSession, ClaudeSettings, ModelChoice, PastSession, Provider, RateWindow,
    SessionInfo, TranscriptItem,
};
use tandom_core::checkpoint::{self, Snapshot};
use tandom_core::limits::{self, LimitSource};
use tandom_core::{turn_end, turns};
use tandom_core::claude::task_output;
use tandom_core::drafts::{DraftAttachment, DraftPrompt, SessionDraft};
use tandom_core::setup::{npm, readiness, setup_step, Npm, Readiness, SetupStep};
use tandom_core::{dev_server, weblinks};

use crate::theme::px;
use tandom_core::{helpers, rules};

use crate::claude_contract::{AgentTask, Capture, ClaudePanelEvent, PanelContext};
use crate::image_view;
use crate::{assets, file_icons, theme, ui};
use complete::CompletionKey;
use history::HistoryList;
use logic::{HistoryRow, ToolKind, ToolLine, NEW_SESSION_TITLE};
use tokens::*;
use render::*;
#[cfg(target_os = "macos")]
pub(crate) use dictate::{clock, microphone_choices, progress_bar, red_dot, Talking};
pub(crate) use transcript::line_counts;
pub(crate) use render::{limit_rings, limit_rows, meter, provider_mark, provider_mark_path, CLAUDE_MARK};
use session::*;
use text_menu::TextMenu;
use transcript::*;

/// The placeholder of a session's input. It is cut, not wrapped, so it has to fit the panel at
/// its narrowest.
fn input_placeholder(provider: Provider, begun: bool, running: bool, chat: bool) -> String {
    match (running, begun) {
        (true, _) => "Add to the queue".to_string(),
        (_, true) if chat => "Ask something else".to_string(),
        (_, true) => "Ask for a change".to_string(),
        _ => format!("Ask {}, or drop files here", provider.name()),
    }
}

/// What an agent in Chats is told: it would take the folder it runs in for a project.
const CHAT_INSTRUCTIONS: &str = "This is a general conversation in Tandom's Chats, not work on a project. The working directory is \
a folder Tandom keeps for these conversations, not a codebase: do not explore it to answer a question. Answer the user directly, \
and search the web when the answer may have changed. When the user asks for a file, write it there and say where it is. Read or \
change one of the user's projects only when their message is about it; a request that names none (\"create a button\") stands on its own.";

/// How often a dev server Claude named is tried before its tab opens, how long apart, and how
/// long each try waits for a connection: up to about 5 s for a server still starting.
const SERVER_PROBES: u32 = 10;
const SERVER_PROBE_EVERY: Duration = Duration::from_millis(500);
const SERVER_PROBE_TIMEOUT: Duration = Duration::from_millis(300);

/// What agentic mode shows next to the conversation, so the panel does not show it as well.
#[derive(Default, Clone, PartialEq)]
pub struct Beside {
    /// The list of sessions, with the earlier ones.
    pub sessions: bool,
    /// The changed files, with the tasks and subagents of the shown session.
    pub changes: bool,
    /// Each repo of the worktree with its branch.
    pub branches: Vec<(SharedString, SharedString)>,
}

/// The usage limits of an agent's account.
#[derive(Default, Clone)]
pub struct Limits {
    /// The latest of each limit, shortest window first.
    pub windows: Vec<RateWindow>,
    /// When `windows` was last heard of, in Unix seconds.
    pub heard_at: Option<u64>,
    /// Why the agent could not tell them when it was last asked.
    pub error: Option<String>,
    /// It is being asked now.
    pub asking: bool,
    /// When it was last asked, in Unix seconds; 0 to ask again.
    asked_at: u64,
}

impl Limits {
    fn sort(&mut self) {
        let rank = |kind: &str| match kind {
            "five_hour" => 0,
            "seven_day" => 1,
            _ => 2,
        };
        self.windows.sort_by_key(|w| rank(&w.kind));
    }
}

/// What every Claude panel knows about the accounts and the models, whichever session told it:
/// the latest usage limits of each agent and the context window of each model. A global, so that a panel
/// opened later (or another ticket's) shows them before its own first turn.
#[derive(Default)]
struct ClaudeUsage {
    limits: BTreeMap<Provider, Limits>,
    /// Full model id to how many tokens fit in its context.
    windows: Vec<(String, u64)>,
}

impl Global for ClaudeUsage {}

/// The latest usage limits of `provider`'s account; empty until they are known.
pub fn usage_limits(provider: Provider, cx: &App) -> Limits {
    cx.try_global::<ClaudeUsage>().and_then(|usage| usage.limits.get(&provider)).cloned().unwrap_or_default()
}

/// How old the limits of an agent that has to be asked for them may get while it is on screen, in
/// seconds. After each of its turns it is asked anyway.
const LIMITS_AGE: u64 = 5 * 60;

/// Whether `provider` has to be asked for its limits ([`ask_limits`]).
pub fn limits_due(provider: Provider, cx: &App) -> bool {
    if limits::source(provider) != LimitSource::Asked {
        return false;
    }
    let known = cx.try_global::<ClaudeUsage>().and_then(|usage| usage.limits.get(&provider));
    known.is_none_or(|known| !known.asking && now_unix().saturating_sub(known.asked_at) >= LIMITS_AGE)
}

/// Asks `provider` for its limits when that is due. What was known stays when it does not answer.
pub fn ask_limits(provider: Provider, cx: &mut App) {
    if !limits_due(provider, cx) {
        return;
    }
    let known = cx.default_global::<ClaudeUsage>().limits.entry(provider).or_default();
    known.asking = true;
    known.asked_at = now_unix();
    let answer = cx.background_spawn(async move { limits::read(provider) });
    cx.spawn(async move |cx| {
        let answer = answer.await;
        cx.update(|cx| {
            let known = cx.default_global::<ClaudeUsage>().limits.entry(provider).or_default();
            known.asking = false;
            match answer {
                Ok(windows) => {
                    known.windows = windows;
                    known.heard_at = Some(now_unix());
                    known.error = None;
                    known.sort();
                }
                Err(e) => known.error = Some(e),
            }
            // A turn ended while it was being asked: what it answered may be from before that.
            if known.asked_at == 0 {
                ask_limits(provider, cx);
            }
        })
    })
    .detach();
}

/// `provider` used some of its limits: it is asked again, also when its session is not on screen,
/// for the warning that a limit is almost reached.
fn limits_changed(provider: Provider, cx: &mut App) {
    if limits::source(provider) == LimitSource::Asked {
        cx.default_global::<ClaudeUsage>().limits.entry(provider).or_default().asked_at = 0;
        ask_limits(provider, cx);
    }
}

/// Calls `changed` when new limits of an agent are known.
pub fn observe_usage<T: 'static>(
    window: &Window,
    cx: &mut Context<T>,
    changed: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> Subscription {
    cx.observe_global_in::<ClaudeUsage>(window, changed)
}

/// One session in the shell's list of them.
pub struct SessionRow {
    pub key: u64,
    pub title: SharedString,
    /// The title before it was cut to fit a tab.
    pub full_title: SharedString,
    pub status: ui::Status,
    /// What it does now, or when it was last used.
    pub line: SharedString,
    /// How long its turn has run.
    pub clock: Option<String>,
    pub active: bool,
    pub provider: Provider,
}

/// How full a conversation's context was after Claude's latest message.
#[derive(Clone)]
struct ContextFill {
    /// The full id of the model that sent it.
    model: Option<String>,
    tokens: u64,
}

pub struct ClaudePanel {
    ctx: PanelContext,
    settings: ClaudeSettings,
    sessions: Vec<Session>,
    active: usize,
    next_key: u64,
    /// The CLI to run instead of the one on the PATH (`WS_CLAUDE_CLI`).
    program: Option<PathBuf>,
    /// Every agent's models (some, like Codex's, read from a file of its CLI): read off the UI
    /// thread when the panel opens and each time the model picker opens.
    agent_models: Vec<(Provider, Vec<ModelChoice>)>,
    /// The version of the Claude Code on this computer, read with the models; `None` until it
    /// answered, or when it is not installed. A model the picker knows this version can not run
    /// is greyed out, instead of failing the turn with an API error.
    claude_cli_version: Option<String>,
    /// Which agents can be used here, and what gets the others going; looked up when the panel opens and each time the agent
    /// picker opens (one may have been installed since). Empty until the first answer.
    agents_ready: Vec<(Provider, Readiness, Option<SetupStep>)>,
    /// The login shell is asked again, for what was installed or set since (Check again).
    agents_checking: bool,
    history: Vec<PastSession>,
    history_loaded: bool,
    /// The history is being read.
    history_loading: bool,
    history_open: bool,
    /// The search field and the keyboard selection of the history popover.
    history_list: HistoryList,
    /// The model popover, which also holds the effort.
    model_open: bool,
    /// The older models are unfolded in that menu.
    older_models: bool,
    /// The provider dropdown is open.
    provider_open: bool,
    permission_open: bool,
    /// The mouse is over the Send button (its arrow lifts a little).
    send_hover: bool,
    /// The popover with the context and the usage limits.
    usage_open: bool,
    /// The picture of a tool row that was clicked, shown over the panel until closed.
    /// Counts popovers opened, so that each plays its enter animation.
    opened: u64,
    /// A line above the input: why something was not attached.
    notice: Option<SharedString>,
    pasted_images: usize,
    tabs_scroll: ScrollHandle,
    /// The session whose tab was last scrolled into view.
    tabs_scrolled_to: Option<u64>,
    /// How wide the row under the input was in the last frame; picks how much the pickers say.
    composer_width: Rc<Cell<Pixels>>,
    /// Agentic mode: the shell gives the panel the whole content area instead of a narrow
    /// sidebar. It drops its own card (background, rounding) so it blends with the app behind it,
    /// and centres the conversation and input in a readable column, like a regular chat screen.
    wide: bool,
    beside: Beside,
    /// The ticket has a git repo (a plain folder may not): only then is there a branch to review.
    has_git: bool,
    /// A task redraws the panel every second while a turn runs, so that its clocks move.
    ticking: bool,
    /// The subagents card was folded down to its header.
    agents_folded: bool,
    /// The right-click menu for text, in the conversation or the input.
    text_menu: Option<TextMenu>,
    /// The popup above the input that completes an `@` file or a `/` command.
    completion: Option<complete::Completion>,
    /// Escape closed that popup for the word that starts at this offset of this session's
    /// input: it stays closed until another word is started.
    completion_closed: Option<(u64, usize)>,
    /// What a prompt can start with after a `/`, as a CLI of this ticket last listed it; `None`
    /// until one has.
    commands_reported: Option<Vec<String>>,
    /// The skills and commands on disk, read when the popup opens.
    commands_found: Vec<api::SlashCommand>,
    /// The commands and subagents as the CLI describes them, and when it was last asked.
    catalog: api::Catalog,
    catalog_read: Option<Instant>,
    /// Undo or Redo is putting files back.
    restoring: bool,
    /// Talking instead of typing.
    #[cfg(target_os = "macos")]
    dictate: dictate::Dictate,
}

impl EventEmitter<ClaudePanelEvent> for ClaudePanel {}

/// The panel goes when its ticket or workspace is closed. Dropping a CLI session stops its
/// process and waits for it (up to seconds): that happens on a thread of its own, not the UI's.
impl Drop for ClaudePanel {
    fn drop(&mut self) {
        let cut = self.cut_all_off();
        let live: Vec<Arc<ClaudeSession>> = self.sessions.iter_mut().filter_map(|session| session.claude.take()).collect();
        if !live.is_empty() || !cut.is_empty() {
            let _ = std::thread::Builder::new().name("claude-shutdown".into()).spawn(move || {
                drop(live);
                cut.iter().for_each(|id| turn_end::settle(Some(id)));
            });
        }
    }
}

/// The program that stands in for the CLI of `provider` in tests: `WS_CODEX_CLI`, `WS_KIMI_CLI`, …
fn stand_in(provider: Provider) -> Option<PathBuf> {
    std::env::var_os(format!("WS_{}_CLI", provider.name().to_ascii_uppercase())).filter(|path| !path.is_empty()).map(PathBuf::from)
}

impl ClaudePanel {
    pub fn new(ctx: PanelContext, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panel = ClaudePanel {
            settings: ctx.settings.clone(),
            sessions: Vec::new(),
            active: 0,
            next_key: 0,
            program: std::env::var_os("WS_CLAUDE_CLI").filter(|path| !path.is_empty()).map(PathBuf::from),
            agent_models: Vec::new(),
            claude_cli_version: None,
            agents_ready: Vec::new(),
            agents_checking: false,
            history: Vec::new(),
            history_loaded: false,
            history_loading: false,
            history_open: false,
            history_list: HistoryList::new(ctx.chat, window, cx),
            model_open: false,
            older_models: false,
            provider_open: false,
            permission_open: false,
            send_hover: false,
            usage_open: false,
            opened: 0,
            notice: None,
            pasted_images: 0,
            tabs_scroll: ScrollHandle::new(),
            tabs_scrolled_to: None,
            composer_width: Rc::new(Cell::new(px(0.))),
            wide: false,
            beside: Beside::default(),
            has_git: true,
            ticking: false,
            agents_folded: false,
            text_menu: None,
            completion: None,
            completion_closed: None,
            commands_reported: None,
            commands_found: Vec::new(),
            catalog: api::Catalog::default(),
            catalog_read: None,
            restoring: false,
            #[cfg(target_os = "macos")]
            dictate: Default::default(),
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
        panel.refresh_models(false, cx);
        panel.refresh_agents(false, cx);
        panel.read_commands(cx);
        panel
    }

    /// Reads every agent's model list again, off the UI thread, with the version of the Claude
    /// Code that would have to run them: a model that one is too old for is not offered. First
    /// what is known, then what the CLI lists when it is asked again (`updated`: it is a new one,
    /// so ask it in any case).
    fn refresh_models(&mut self, updated: bool, cx: &mut Context<Self>) {
        let options = ClaudeOptions { connection: self.settings.connection, program: self.program.clone(), ..Default::default() };
        cx.spawn(async move |this, cx| {
            Self::show_models(&this, cx).await;
            cx.background_spawn(async move { api::refresh_models(&options, updated) }).await;
            Self::show_models(&this, cx).await;
        })
        .detach();
    }

    async fn show_models(this: &WeakEntity<Self>, cx: &mut AsyncApp) {
        let (models, claude) = cx
            .background_spawn(async move {
                let models = Provider::ALL.into_iter().map(|p| (p, api::models_for(p))).collect::<Vec<_>>();
                (models, api::installed_cli_once(Provider::Claude).version)
            })
            .await;
        this.update(cx, |this, cx| {
            if this.agent_models != models || this.claude_cli_version != claude {
                this.agent_models = models;
                this.claude_cli_version = claude;
                cx.notify();
            }
        })
        .ok();
    }

    /// Something may have been installed, or the shell profile changed: asks the login shell again
    /// and looks which agents can be used now.
    pub fn check_agents_again(&mut self, cx: &mut Context<Self>) {
        if self.agents_checking {
            return;
        }
        self.agents_checking = true;
        self.notice = None;
        self.refresh_agents(true, cx);
        cx.notify();
    }

    /// Looks up which agents can be used here, off the UI thread. `ask_shell`: with the PATH and
    /// the key the login shell has now.
    fn refresh_agents(&mut self, ask_shell: bool, cx: &mut Context<Self>) {
        let connection = self.settings.connection;
        cx.spawn(async move |this, cx| {
            let ready = cx
                .background_spawn(async move {
                    let look = |p| if stand_in(p).is_some() { Readiness::Ready } else { readiness(p, connection) };
                    if ask_shell {
                        tandom_core::env::read_again();
                    }
                    let found: Vec<_> = Provider::ALL.into_iter().map(|p| (p, look(p))).collect();
                    // only asked when there is something to install
                    let npm = if found.iter().any(|(_, ready)| *ready == Readiness::NotInstalled) { npm() } else { Npm::Global };
                    found.into_iter().map(|(p, ready)| (p, ready, setup_step(p, ready, npm))).collect::<Vec<_>>()
                })
                .await;
            let new = this
                .update(cx, |this, cx| {
                    if ask_shell {
                        this.agents_checking = false;
                        cx.notify();
                    }
                    let before = std::mem::replace(&mut this.agents_ready, ready);
                    if this.agents_ready != before {
                        cx.notify();
                    }
                    let could = |p: Provider| before.iter().any(|(other, ready, _)| *other == p && !ready.usable());
                    this.agents_ready.iter().filter(|(p, ready, _)| ready.usable() && could(*p)).map(|(p, ..)| *p).collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if new.is_empty() {
                return;
            }
            // one that was not there before: its version and its models are not known yet
            cx.background_spawn(async move { new.into_iter().for_each(|p| drop(api::installed_cli(p))) }).await;
            this.update(cx, |this, cx| this.refresh_models(true, cx)).ok();
        })
        .detach();
    }

    /// Whether `provider` can be used here; taken to be so until it was looked up.
    fn agent_ready(&self, provider: Provider) -> (Readiness, Option<SetupStep>) {
        self.agents_ready.iter().find(|(p, ..)| *p == provider).map_or((Readiness::Ready, None), |(_, ready, step)| (*ready, step.clone()))
    }

    /// The button beside an agent that is not ready: its command runs in a terminal tab, or its
    /// page opens and the line above the input says what to do with it.
    fn set_up_agent(&mut self, provider: Provider, step: &SetupStep, cx: &mut Context<Self>) {
        self.provider_open = false;
        match step {
            SetupStep::Run(command) => {
                let title = format!("Set up {}", provider.cli_name());
                cx.emit(ClaudePanelEvent::RunInTerminal { title, command: command.clone() });
            }
            SetupStep::Open { url, then, .. } => {
                self.notice = Some((*then).into());
                cx.emit(ClaudePanelEvent::OpenLink(url.to_string()));
            }
        }
        cx.notify();
    }

    /// The models offered for `provider`; only "Default" until they were read.
    fn models(&self, provider: Provider) -> Vec<ModelChoice> {
        self.agent_models
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, models)| models.clone())
            .unwrap_or_else(|| vec![ModelChoice { id: None, label: "Default".to_string() }])
    }

    /// The shell calls this on every other open panel when one panel changed the settings.
    pub fn set_settings(&mut self, settings: ClaudeSettings, cx: &mut Context<Self>) {
        self.apply_settings(settings);
        cx.notify();
    }

    /// Another colour was picked for the workspace.
    pub fn set_accent(&mut self, accent: crate::theme::Tone, cx: &mut Context<Self>) {
        self.ctx.accent = accent;
        cx.notify();
    }

    /// The workspace's project instructions changed; new sessions pick them up at once (an
    /// already-running session keeps whatever it was started with).
    pub fn set_project_instructions(&mut self, text: String, cx: &mut Context<Self>) {
        self.ctx.project_instructions = text;
        cx.notify();
    }

    /// Another projects folder was chosen; for conversations that start from now on.
    pub fn set_projects_dir(&mut self, dir: PathBuf) {
        self.ctx.projects_dir = dir;
    }

    pub fn set_has_git(&mut self, has_git: bool, cx: &mut Context<Self>) {
        if self.has_git != has_git {
            self.has_git = has_git;
            cx.notify();
        }
    }

    /// The shell calls this every render with whether agentic mode is on and what shows next to
    /// the conversation there, so the panel always draws for the layout it is in.
    pub fn set_layout(&mut self, wide: bool, beside: Beside, cx: &mut Context<Self>) {
        if self.wide != wide || self.beside != beside {
            self.wide = wide;
            self.beside = beside;
            cx.notify();
        }
    }

    /// Focuses the message box of the shown session.
    pub fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get(self.active) {
            session.input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// A turn is in progress in one of the sessions.
    pub fn is_running(&self) -> bool {
        self.sessions.iter().any(|session| session.running)
    }

    /// A call in one of the sessions waits for Allow or an answer.
    pub fn waits_for_user(&self) -> bool {
        self.sessions.iter().any(|session| session.waits_for_user())
    }

    /// Like [`Self::is_running`], and also a turn the CLI began on its own, after a background task.
    pub fn in_turn(&self) -> bool {
        self.sessions.iter().any(|session| session.running || session.agents.in_turn())
    }

    /// An agent works in one of the sessions and would stand still if the Mac went to sleep.
    pub fn needs_awake(&self) -> bool {
        let now = now_unix();
        self.sessions.iter().any(|session| session.needs_awake(now))
    }

    /// The sessions that quitting would stop, by the agent's name and their title: a turn runs, or
    /// a subagent or command it left in the background.
    pub fn busy_sessions(&self) -> Vec<(&'static str, SharedString)> {
        self.sessions
            .iter()
            .filter(|session| session.running || session.agents.busy())
            .map(|session| (session.info.provider.name(), tab_title(&session.info)))
            .collect()
    }

    /// What was typed or queued in the sessions and not sent, for the next start.
    pub fn drafts(&self, cx: &App) -> Vec<SessionDraft> {
        let prompt = |text: &str, attachments: &[Pending]| DraftPrompt {
            text: text.to_string(),
            attachments: attachments.iter().map(|p| DraftAttachment::new(&p.name, &p.attachment, p.is_dir)).collect(),
        };
        let draft = |(tab, session): (usize, &Session)| {
            // a prompt the CLI had not taken yet goes first
            let unsent = session.unsent.iter().map(|(text, attachments)| prompt(text, attachments));
            let queued = session.queue.iter().map(|queued| match queued.editing {
                true => prompt(&queued.input.read(cx).value(), &queued.attachments),
                false => prompt(&queued.text, &queued.attachments),
            });
            SessionDraft {
                tab,
                id: session.info.id.clone(),
                input: prompt(&session.input.read(cx).value(), &session.attachments),
                queue: unsent.chain(queued).filter(|prompt| !prompt.is_empty()).collect(),
            }
        };
        self.sessions.iter().enumerate().map(draft).filter(|draft| !draft.is_empty()).collect()
    }

    /// Puts back what [`Self::drafts`] gave in the last run. Nothing is sent: the queue is on hold until
    /// the user goes on.
    pub fn restore_drafts(&mut self, drafts: Vec<SessionDraft>, window: &mut Window, cx: &mut Context<Self>) {
        let mut gone = Vec::new();
        let mut attached = |attachments: Vec<DraftAttachment>| -> Vec<Pending> {
            let mut pending = Vec::new();
            for attachment in attachments {
                match attachment.restore() {
                    Ok((name, attachment, is_dir)) => pending.push(Pending::new(name.into(), attachment, is_dir)),
                    Err(name) => gone.push(name),
                }
            }
            pending
        };
        for draft in drafts {
            let ids: Vec<Option<&str>> = self.sessions.iter().map(|session| session.info.id.as_deref()).collect();
            let ix = draft.place(&ids);
            let Some(session) = self.sessions.get_mut(ix) else {
                continue;
            };
            let key = session.key;
            put_back(&session.input, draft.input.text, window, cx);
            session.attachments = attached(draft.input.attachments);
            for prompt in draft.queue {
                let pending = attached(prompt.attachments);
                if !prompt.text.trim().is_empty() || !pending.is_empty() {
                    self.enqueue(key, prompt.text, pending, window, cx);
                }
            }
            if let Some(session) = self.session_mut(key) {
                session.queue_paused = !session.queue.is_empty();
            }
        }
        if !gone.is_empty() {
            self.notice = Some(format!("No longer there, so not attached again: {}", gone.join(", ")).into());
        }
        cx.notify();
    }

    /// Every session of this ticket, in the order of the tabs.
    pub fn session_rows(&self) -> Vec<SessionRow> {
        let now = now_unix();
        let row = |(ix, session): (usize, &Session)| {
            let status = render::status_of(session);
            let working = session.items.iter().rev().find_map(|item| match item {
                Item::Tools(group) => group.rows.iter().rev().find(|row| row.ok.is_none()),
                _ => None,
            });
            let last_used = || {
                let id = session.info.id.as_deref()?;
                self.history.iter().find(|past| past.id == id).map(|past| logic::ago(now, past.modified_unix))
            };
            let line = match status {
                ui::Status::NeedsYou => session.waits_for().unwrap_or("Needs you").to_string(),
                ui::Status::Working => match working {
                    Some(row) => format!("{} {}", logic::doing(&row.line.verb), row.line.detail),
                    None => "Working".to_string(),
                },
                ui::Status::Failed => "Stopped with an error".to_string(),
                ui::Status::Done => session.ended.map_or("Finished".to_string(), |at| format!("Finished {}", logic::ago(now, at))),
                ui::Status::Idle if session.items.is_empty() && session.info.id.is_none() => "Not started".to_string(),
                ui::Status::Idle => match session.ended {
                    Some(at) => format!("Finished {}", logic::ago(now, at)),
                    None => last_used().map_or("Finished".to_string(), |ago| format!("Last used {ago}")),
                },
            };
            SessionRow {
                key: session.key,
                title: tab_title(&session.info),
                full_title: full_title(&session.info),
                status,
                line: line.into(),
                clock: session.turn_started.filter(|_| session.running).map(|at| logic::clock(at.elapsed())),
                active: ix == self.active,
                provider: session.info.provider,
            }
        };
        self.sessions.iter().enumerate().map(row).collect()
    }

    /// The latest earlier sessions that are not open, for the end of the shell's list; read from
    /// disk the first time.
    pub fn earlier_sessions(&mut self, count: usize, cx: &mut Context<Self>) -> Vec<PastSession> {
        if !self.history_loaded && !self.history_loading {
            self.read_history(cx);
        }
        let open = |past: &PastSession| self.sessions.iter().any(|session| session.info.id.as_deref() == Some(past.id.as_str()));
        self.history.iter().filter(|past| !open(past)).take(count).cloned().collect()
    }

    /// Something was said in the shown session: there can be changes to look at.
    pub fn started(&self) -> bool {
        self.sessions.get(self.active).is_some_and(|session| session.running || session.info.id.is_some() || !session.items.is_empty())
    }

    /// Something was asked in one of the sessions.
    pub fn started_any(&self) -> bool {
        self.sessions.iter().any(|session| session.running || session.info.id.is_some() || !session.items.is_empty())
    }

    /// How full the shown session's context is, and that in words.
    pub fn context_fill(&self, cx: &App) -> Option<(f64, String)> {
        let context = self.sessions.get(self.active)?.context.as_ref()?;
        let window = logic::context_window(context.model.as_deref(), &cx.try_global::<ClaudeUsage>()?.windows);
        let fraction = logic::fraction(context.tokens, window)?;
        Some((fraction, render::context_line(context, window, Some(fraction))))
    }

    /// The agent of the session whose tab is shown.
    pub fn active_provider(&self) -> Option<Provider> {
        self.sessions.get(self.active).map(|session| session.info.provider)
    }

    /// The key of the session whose tab is shown.
    pub fn active_session_key(&self) -> Option<u64> {
        self.sessions.get(self.active).map(|session| session.key)
    }

    /// Shows the session with this key (a notification about it was clicked). False when it was
    /// closed since.
    pub fn show_session(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return false;
        };
        self.history_open = false;
        self.select(ix, window, cx);
        true
    }

    /// The same for a place in the row of tabs, as the saved sessions of a ticket have.
    pub fn show_session_at(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.select(ix, window, cx);
    }

    /// The shown session is in view (the shell shows this panel in the active window): its tab
    /// loses its dot.
    pub fn mark_seen(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get_mut(self.active).filter(|session| session.mark.is_some()) {
            session.mark = None;
            cx.notify();
        }
    }

    /// The subagents and background commands over every session of this ticket: what runs, and
    /// what ended and is still in its session's card.
    pub fn agent_tasks(&self) -> Vec<AgentTask> {
        self.sessions
            .iter()
            .flat_map(|session| {
                Self::agent_card_rows(session).into_iter().map(|row| AgentTask {
                    session: session.key,
                    label: row.name().to_string(),
                    detail: agents::row_detail(&row),
                    task_id: row.task_id,
                    started: row.started,
                    took: row.took,
                    ended: row.ended,
                })
            })
            .collect()
    }

    /// Shows what the task `task_id` of a session was given and what came of it, in its card.
    pub fn show_task(&mut self, key: u64, task_id: &str, cx: &mut Context<Self>) {
        self.agents_folded = false;
        if let Some(run) = self.session_mut(key).and_then(|session| session.agents.run_mut(task_id)) {
            run.open = true;
        }
        self.read_task_outputs(cx);
        cx.notify();
    }

    /// Opens or closes the details of a task in the card.
    fn toggle_task(&mut self, key: u64, task_id: &str, cx: &mut Context<Self>) {
        if let Some(run) = self.session_mut(key).and_then(|session| session.agents.run_mut(task_id)) {
            run.open = !run.open;
        }
        self.read_task_outputs(cx);
        cx.notify();
    }

    /// Takes a task that ended out of the card.
    fn dismiss_task(&mut self, key: u64, task_id: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.session_mut(key) {
            session.agents.dismiss(task_id);
            cx.notify();
        }
    }

    /// Reads again what the commands whose details are open have printed.
    fn read_task_outputs(&mut self, cx: &mut Context<Self>) {
        for session in &mut self.sessions {
            let key = session.key;
            for run in session.agents.runs.iter_mut().filter(|run| run.wants_output()) {
                run.read_at = Some(Instant::now());
                // named when the command ends, before that only in the result of its call
                let file = run.output_file.clone().or_else(|| {
                    let call = call_row(&session.items, run.tool_use_id.as_deref()?)?;
                    task_output::task_output_file(call.output.as_deref()?)
                });
                let Some(file) = file else {
                    continue;
                };
                let task_id = run.task_id.clone();
                cx.spawn(async move |this, cx| {
                    let Some(text) = cx.background_spawn(async move { task_output::read_task_output(&file) }).await else {
                        return;
                    };
                    this.update(cx, |this, cx| {
                        let run = this.session_mut(key).and_then(|session| session.agents.run_mut(&task_id));
                        if run.is_some_and(|run| run.printed(text)) {
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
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
        let row = |run: &agents::AgentRun| agents::CardRow::of(run, run.tool_use_id.as_deref().filter(|_| run.open).and_then(|id| call_row(&session.items, id)));
        if session.agents.reported {
            return session.agents.runs.iter().map(row).collect();
        }
        Self::agent_rows(session)
            .map(|row| agents::CardRow {
                task_id: None,
                started: row.started,
                exit_code: None,
                details: None,
                description: row.line.detail.clone().into(),
                kind: None,
                background: false,
                shell: false,
                activity: None,
                took: row.started.elapsed(),
                tool_uses: 0,
                ended: None,
            })
            .chain(session.agents.commands().map(row))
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

    /// Adds what another part of the app captured ("Add to Claude" in a browser tab or the
    /// terminal) to the input of the session that is shown, and puts the cursor there: nothing is
    /// sent, so the user can add more and say what to do with it.
    pub fn attach_captures(&mut self, captures: Vec<Capture>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(self.active) else {
            return;
        };
        let key = session.key;
        self.history_open = false;
        self.notice = None;
        session.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
        cx.spawn(async move |this, cx| {
            // Text becomes a file the agent reads: disk work.
            let loaded = cx
                .background_spawn(async move {
                    captures
                        .into_iter()
                        .map(|capture| match capture {
                            Capture::Image { name, media_type, data } => {
                                Ok((name.clone(), api::Attachment::Image { media_type, data: data.into(), name }))
                            }
                            Capture::Text { name, text } => {
                                logic::text_attachment_file(&name, &text).map(|path| (name, api::Attachment::File(path)))
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                let mut errors = Vec::new();
                for result in loaded {
                    match result {
                        Ok((name, attachment)) => {
                            // the same page or terminal captured again: both stay, told apart
                            let taken = this.session_mut(key).map(|session| session.attachments.as_slice()).unwrap_or_default();
                            let name = logic::unique_attachment_name(&name, taken.iter().map(|pending| pending.name.as_ref()));
                            this.add_attachment(key, name.into(), attachment, false);
                        }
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
                .placeholder(input_placeholder(info.provider, false, false, self.ctx.chat))
                .auto_grow(2, 10)
                .submit_on_enter(true)
        });
        let input_events = cx.subscribe_in(&input, window, move |this, _input, event: &InputEvent, window, cx| {
            match event {
                InputEvent::PressEnter { shift: false, .. } => this.send(key, window, cx),
                // the Send button lights up once there is text
                InputEvent::Change => {
                    this.update_completion(key, window, cx);
                    #[cfg(target_os = "macos")]
                    this.dictation_typed(key, cx);
                    cx.notify();
                }
                _ => {}
            }
        });
        Session {
            key,
            needs_transcript: info.id.is_some(),
            agents: agents::Agents::default(),
            todos: api::TodoList::default(),
            todos_folded: false,
            asking: Default::default(),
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
            ended: None,
            quiet_since: None,
            turn_tokens: (0, 0),
            message_tokens: HashMap::new(),
            turn_first_item: 0,
            turn_before: None,
            preparing: false,
            turn_began: Instant::now(),
            ran_commands: false,
            others: undo::Others::default(),
            settling: None,
            undo_notes: Vec::new(),
            sent_model: None,
            sent_mode: String::new(),
            unsent: None,
            queue: Vec::new(),
            queue_paused: false,
            limit: None,
            placeholder: String::new(),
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
            list: {
                // every row is measured once (and again after a reset), so the scrollbar and a
                // scroll to the top know the whole height; after that only the rows on screen
                let list = ListState::new(0, ListAlignment::Top, px(600.)).measure_all();
                list.set_follow_mode(FollowMode::Tail);
                list
            },
            entered: Entered::new(0),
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
        // Claude always starts on a concrete model: the settings' default, else the CLI's.
        let model = self
            .settings
            .default_model_for(provider)
            .or_else(|| (provider == Provider::Claude).then(api::default_claude_model));
        SessionInfo {
            provider,
            model,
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

    /// The plus: a new session in a new tab.
    pub fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = self.new_info();
        let session = self.make_session(info, window, cx);
        self.sessions.push(session);
        self.select(self.sessions.len() - 1, window, cx);
    }

    /// New chat: the conversation nothing was said in yet, else a new one.
    pub fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blank = |session: &Session| {
            session.info.id.is_none() && !session.running && session.items.is_empty() && session.queue.is_empty()
        };
        let found = self.sessions.get(self.active).filter(|session| blank(session)).map(|_| self.active);
        match found.or_else(|| self.sessions.iter().position(blank)) {
            Some(ix) => self.select(ix, window, cx),
            None => self.new_tab(window, cx),
        }
        self.read_history(cx);
    }

    /// Escape in Chats: closes the popover that is open, if any.
    fn close_popovers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let open = self.history_open || self.provider_open || self.model_open || self.permission_open || self.usage_open;
        if open {
            (self.history_open, self.provider_open, self.model_open, self.permission_open, self.usage_open) = (false, false, false, false, false);
            self.focus_input(window, cx);
            cx.notify();
        }
        open
    }

    /// Chats has no tabs to close: a conversation that is not shown, has nothing going on and is in
    /// the history goes, and its process with it. Choosing it there opens it again.
    fn tidy_chats(&mut self, cx: &mut Context<Self>) {
        let Some(shown) = self.active_session_key().filter(|_| self.ctx.chat) else {
            return;
        };
        let done = |session: &Session, cx: &App| {
            session.key != shown
                && !session.running
                && session.mark.is_none()
                && session.queue.is_empty()
                && session.attachments.is_empty()
                && !session.agents.busy()
                && session.input.read(cx).value().trim().is_empty()
                && self.history.iter().any(|past| session.info.id.as_deref() == Some(past.id.as_str()))
        };
        let keys: Vec<u64> = self.sessions.iter().filter(|session| done(session, cx)).map(|session| session.key).collect();
        if keys.is_empty() {
            return;
        }
        for key in keys {
            let cut = self.cut_off(key);
            if let Some(ix) = self.sessions.iter().position(|session| session.key == key) {
                stop_closed(self.sessions.remove(ix).claude, cut, cx);
            }
        }
        self.active = self.sessions.iter().position(|session| session.key == shown).unwrap_or(0);
        self.emit_sessions(cx);
    }

    /// New session: the tab that is shown starts over, its session closed (asked first while it
    /// works or has prompts queued). A tab that has not begun is kept as it is.
    fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(self.active) else {
            self.new_tab(window, cx);
            return;
        };
        let begun = session.info.id.is_some() || session.running || !session.items.is_empty();
        if !begun && session.queue.is_empty() {
            self.select(self.active, window, cx);
            return;
        }
        self.request_end(session.key, End::Restart, window, cx);
    }

    /// Closes the session of `key` and starts a new one in its tab.
    fn restart(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return;
        };
        // (the model button's CLI default comes from the session shown, the one closed here)
        let info = self.new_info();
        let fresh = self.make_session(info, window, cx);
        let cut = self.cut_off(key);
        let closed = std::mem::replace(&mut self.sessions[ix], fresh);
        stop_closed(closed.claude, cut, cx);
        self.select(ix, window, cx);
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
    pub fn open_past(&mut self, past: PastSession, window: &mut Window, cx: &mut Context<Self>) {
        self.history_open = false;
        if let Some(ix) = self.sessions.iter().position(|s| s.info.id.as_deref() == Some(past.id.as_str())) {
            self.select(ix, window, cx);
            return;
        }
        let title = logic::title_from_prompt(&past.full_title, None);
        let full_title = logic::full_title(&past.full_title, None);
        let info = SessionInfo { id: Some(past.id), title, full_title, ..self.new_info_for(past.provider) };
        let session = self.make_session(info, window, cx);
        self.sessions.push(session);
        self.select(self.sessions.len() - 1, window, cx);
    }

    pub fn request_close(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.request_end(key, End::Close, window, cx);
    }

    /// Ends the session of `key` the way `end` says, after asking when that stops it or drops
    /// queued prompts.
    fn request_end(&mut self, key: u64, end: End, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.iter().find(|session| session.key == key) else {
            return;
        };
        let queued = session.queue.len();
        if !session.running && queued == 0 {
            end.run(self, key, window, cx);
            return;
        }
        let title = tab_title(&session.info);
        let name = session.info.provider.name();
        let prompts = if queued == 1 { "1 queued prompt".to_string() } else { format!("{queued} queued prompts") };
        let (doing, stop_ok, ok) = match end {
            End::Close => ("Closing the session", "Stop and close", "Close"),
            End::Restart => ("Starting a new session", "Stop and start new", "Start new"),
        };
        let (description, ok) = match (session.running, queued) {
            (true, 0) => (format!("{name} is still working in \"{title}\". {doing} stops it."), stop_ok),
            (true, _) => {
                (format!("{name} is still working in \"{title}\". {doing} stops it and drops the {prompts}."), stop_ok)
            }
            (false, _) => (format!("\"{title}\" has {prompts} that were not sent. {doing} drops them."), ok),
        };
        let heading = match end {
            End::Close => "Close this session?",
            End::Restart => "Start a new session?",
        };
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .title(heading)
                .description(description.clone())
                .ok_text(ok)
                // it stops work: the focus is on Cancel, so that a stray Return or Space does not
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    view.update(cx, |this, cx| end.run(this, key, window, cx)).ok();
                    true
                })
        });
    }

    fn close(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return;
        };
        let cut = self.cut_off(key);
        let closed = self.sessions.remove(ix);
        stop_closed(closed.claude, cut, cx);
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

    /// Shows a picture (of a clicked tool row or attachment) in a dialog over the window, in the
    /// same viewer as a picture's tab: zoom, move, open in the system's app. Escape, the close
    /// button or a click beside it closes it.
    fn show_image(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name: SharedString =
            path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string()).into();
        self.show_image_named(path, name, window, cx);
    }

    /// [`Self::show_image`] with another title (a pasted picture's name, not its temporary file's).
    fn show_image_named(&mut self, path: PathBuf, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        image_view::open_dialog(path, name, window, cx);
    }

    /// A click on an attachment (in the input or in a sent prompt): a picture shows in the
    /// viewer, any other file opens in the editor.
    pub(super) fn open_attachment(&mut self, attachment: api::Attachment, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        match attachment {
            api::Attachment::File(path) if !is_dir => cx.emit(ClaudePanelEvent::OpenFile { path, line: None }),
            api::Attachment::File(_) => {}
            api::Attachment::Image { media_type, data, name } => {
                // a pasted picture lives only in memory: the viewer reads it from a file
                let title: SharedString = name.clone().into();
                cx.spawn_in(window, async move |this, cx| {
                    let written = cx.background_spawn(async move { logic::attachment_file(&media_type, &data, &name) }).await;
                    this.update_in(cx, |this, window, cx| match written {
                        Ok(path) => this.show_image_named(path, title, window, cx),
                        Err(error) => {
                            this.notice = Some(error.into());
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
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
            let (transcript, turns) =
                cx.background_spawn(async move { (api::load_past_transcript(provider, &cwd, &id), turns::load(&id, now_unix())) }).await;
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
                // a session saved before the whole title was kept
                if session.info.full_title.is_none() {
                    let first = transcript.iter().find_map(|item| match item {
                        TranscriptItem::User(text) => Some(text),
                        _ => None,
                    });
                    session.info.full_title =
                        first.filter(|text| logic::title_from_prompt(text, None) == session.info.title).and_then(|text| logic::full_title(text, None));
                }
                let mut earlier = Vec::new();
                for item in transcript {
                    match item {
                        TranscriptItem::User(text) => {
                            earlier.push(Item::User { text: text.into(), attachments: Vec::new(), expanded: false })
                        }
                        TranscriptItem::Assistant(text) => {
                            earlier.push(Item::Assistant(cx.new(|cx| TextViewState::markdown(&weblinks::linkify_markdown(&text), cx))))
                        }
                        TranscriptItem::Tool { name, summary, ok, detail, output } => {
                            let line = logic::tool_line(&name, &summary, &roots);
                            let row = ToolRow {
                                name,
                                line,
                                ok: Some(ok),
                                denied: false,
                                pending_permission: None,
                                declined: false,
                                asking: None,
                                fail_reason: None,
                                detail,
                                output,
                                details_open: false,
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
                undo::put_back(&mut earlier, &mut session.undo_notes, turns, &roots);
                earlier.push(Item::Note(note.into()));
                // (a prompt can have been sent meanwhile)
                session.turn_first_item += earlier.len();
                // anything said since the session was opened stays after the earlier messages
                earlier.append(&mut session.items);
                session.items = earlier;
                session.rebuild_list();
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
        let own = tandom_core::isolate::for_agent(&self.ctx.ticket_dir).unwrap_or_default();
        let helpers = if info.provider.runs_claude_code() { helpers::list(&helpers::dir()) } else { Vec::new() };
        let asked = helpers::instructions(&helpers, &self.settings.helpers, &self.ctx.workspace_key);
        let mut rules = if info.provider.runs_claude_code() {
            let workspace = self.ctx.workspace_key.as_str();
            let off = helpers::denied(&helpers, &self.settings.helpers, workspace);
            let mut deny = rules::deny("Agent", off.iter().map(String::as_str));
            deny.extend(rules::deny("Skill", self.settings.skills_off.names(workspace)));
            rules::Rules { allow: self.settings.allowed.get(workspace).cloned().unwrap_or_default(), deny }
        } else {
            rules::Rules::default()
        };
        let (chat, projects) = match self.ctx.chat {
            true => (CHAT_INSTRUCTIONS, tandom_core::chat_tools::projects_note(&self.ctx.projects_dir)),
            false => ("", String::new()),
        };
        if self.ctx.chat && info.provider.runs_claude_code() {
            rules.allow.extend(tandom_core::chat_tools::look_rules(&self.ctx.projects_dir));
        }
        let parts: Vec<&str> = [chat, projects.as_str(), self.settings.general_instructions.trim(), self.ctx.project_instructions.trim(), own.as_str(), asked.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        ClaudeOptions {
            provider: info.provider,
            model: info.model.clone(),
            effort: info.effort.clone(),
            resume: info.id.clone(),
            // and where captured text is written ("Add to Claude" in the browser and the
            // terminal), so that reading it needs no permission
            add_dirs: self.ctx.add_dirs.iter().cloned().chain([logic::attachments_dir()]).collect(),
            permission_mode: Some(self.mode_of(info).to_string()),
            connection: self.settings.connection,
            program: if info.provider.runs_claude_code() { self.program.clone() } else { stand_in(info.provider) },
            system_prompt_addition: (!parts.is_empty()).then(|| parts.join("\n\n")),
            mcp_servers: {
                // Tandom's own (its browser and terminals), when the app serves them; a server
                // of the user's under the same name gives way
                // (Chats has them in a form of its own, `tandom_core::chat_tools`)
                let own = tandom_core::app_tools::server_config(&self.ctx.ticket_dir);
                let serving = own.is_some();
                let theirs = self.settings.mcp_servers.iter().filter(|s| s.enabled && !(serving && s.name == tandom_core::app_tools::SERVER_NAME));
                theirs.cloned().chain(own).collect()
            },
            rules,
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
        #[cfg(target_os = "macos")]
        if self.enter_ends_dictation(key, cx) {
            return;
        }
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
        session.list.set_follow_mode(FollowMode::Tail);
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
        let mode = self.mode_of(&self.sessions[ix].info).to_string();
        // Two sessions at work in the same files: a command of the other one can still run.
        let commands_run = self.sessions.iter().any(|other| other.key != key && other.may_change_files() && other.ran_commands);
        let session = &mut self.sessions[ix];
        session.others = undo::Others { files: Default::default(), ran_commands: commands_run };
        // (one it left in the background)
        session.ran_commands = session.agents.busy();
        session.turn_began = Instant::now();
        session.turn_before = None;
        session.preparing = true;
        // a prompt sent by hand (or "Send now") lets a paused queue go on after it
        session.queue_paused = false;
        session.limit = None;
        session.send_next = false;
        let names: Vec<SharedString> = pending.iter().map(|p| p.name.clone()).collect();
        let attachments: Vec<api::Attachment> = pending.iter().map(|p| p.attachment.clone()).collect();

        let mut titled = false;
        if session.info.title.is_empty() {
            let attached = names.first().map(|name| name.as_ref());
            session.info.title = logic::title_from_prompt(&text, attached);
            session.info.full_title = logic::full_title(&text, attached);
            titled = true;
        }
        // a task list on which everything was done has had its say, and so have failed tasks
        session.agents.dismiss_failed();
        if session.todos.all_done() {
            session.todos.clear();
        }
        session.turn_first_item = session.items.len();
        session.items.push(Item::User { text: text.clone().into(), attachments: pending.clone(), expanded: false });
        session.running = true;
        // the time, so that it is also later than the turns kept from before a restart
        session.turn = now_unix().max(session.turn + 1);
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
        session.list.set_follow_mode(FollowMode::Tail);
        session.needs_transcript = false;

        // The files as they are now, for Undo, before the agent can touch them.
        let turn = session.turn;
        let settling = session.settling.take();
        let dirs = self.ctx.add_dirs.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(settling) = settling {
                // (an error: it is closed, as it always ends)
                let _ = settling.recv().await;
            }
            let before = cx.background_spawn(async move { checkpoint::snapshot(&dirs) }).await;
            this.update_in(cx, |this, window, cx| this.send_prepared(key, turn, before, text, attachments, window, cx)).ok();
        })
        .detach();
        if titled {
            // the tab got wider: keep it in view
            self.tabs_scrolled_to = None;
            self.emit_sessions(cx);
        }
        cx.notify();
    }

    /// The files were looked at: now the prompt goes out.
    #[allow(clippy::too_many_arguments)]
    fn send_prepared(
        &mut self,
        key: u64,
        turn: u64,
        before: Snapshot,
        text: String,
        attachments: Vec<api::Attachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key && session.turn == turn && session.running) else {
            return;
        };
        let options = self.options_for(&self.sessions[ix].info);
        let settings = self.settings.clone();
        let session = &mut self.sessions[ix];
        session.preparing = false;
        if session.stop_requested {
            // nothing was sent yet: the prompt goes back into the input
            let input_is_empty = session.input.read(cx).value().trim().is_empty() && session.attachments.is_empty();
            if let Some((text, pending)) = session.unsent.take().filter(|_| input_is_empty) {
                put_back(&session.input, text, window, cx);
                session.attachments = pending;
                if session.items.len() == session.turn_first_item + 1 {
                    session.items.pop();
                }
            }
            let end = end_turn(session, &settings, false, &[]);
            self.emit_turn_end(end, cx);
            self.send_from_queue(key, window, cx);
            cx.notify();
            return;
        }
        session.turn_before = (!before.is_empty() || !before.failed().is_empty()).then_some(before);
        // (a command takes all that follows it as its own text)
        let notes = if text.starts_with('/') { None } else { session.take_undo_notes() };
        let told = notes.is_some();
        let text = match notes {
            Some(notes) => format!("{text}\n\n{notes}"),
            None => text,
        };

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
        if told {
            self.keep_turns(key, None, cx);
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
            // Everything that came in meanwhile is handled in one go (a fast answer sends many
            // small text events), with at most one notify.
            while let Ok(first) = rx.recv().await {
                let mut events = vec![first];
                while let Ok(event) = rx.try_recv() {
                    events.push(event);
                }
                let alive = this.update_in(cx, |this, window, cx| {
                    let mut redraw = false;
                    for event in events {
                        redraw |= this.on_claude_event(key, event, window, cx);
                    }
                    if redraw {
                        cx.notify();
                    }
                });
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
                    // closed meanwhile; dropping `started` stops the process, which can take a moment
                    cx.background_spawn(async move { drop(started) }).detach();
                    return;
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
            put_back(&session.input, text, window, cx);
            session.attachments = pending;
            if matches!(session.items.last(), Some(Item::User { .. }))
                && session.items.len() == session.turn_first_item + 1
            {
                session.items.pop();
            }
        }
        if logic::login_needed(&message) {
            session.attention = Some(logic::login_reason(session.info.provider));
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
        // (a prompt that is not sent yet is held back by `send_prepared`)
        if let Some(claude) = session.claude.as_ref().filter(|_| !session.preparing) {
            claude.stop();
        }
        cx.notify();
    }

    /// Answers a tool's permission prompt ([`PendingPermission`]): it runs, once or from now on, or
    /// Claude is told the user did not allow it. Does nothing if the row was already answered or
    /// is gone.
    fn respond_permission(&mut self, key: u64, request_id: String, permit: Permit, window: &mut Window, cx: &mut Context<Self>) {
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
        row.declined = permit == Permit::Deny;
        if let Some(claude) = &session.claude {
            match permit {
                Permit::Always => claude.always_allow(&request_id, &pending.input, &pending.always),
                _ => claude.respond_permission(&request_id, permit == Permit::Once, &pending.input),
            }
        }
        // (the click took the keyboard from the input)
        session.input.update(cx, |input, cx| input.focus(window, cx));
        if permit == Permit::Always {
            cx.emit(ClaudePanelEvent::AlwaysAllow { workspace: self.ctx.workspace_key.clone(), rules: pending.always });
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
        session.attachments.push(Pending::new(name, attachment, is_dir));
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
                        data: image.bytes.as_slice().into(),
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

    /// The CLI of `provider` was updated: its sessions that have a process run the old program,
    /// so they start the new one (and resume) before their next turn. Returns whether there was
    /// such a session.
    pub fn cli_updated(&mut self, provider: Provider, cx: &mut Context<Self>) -> bool {
        if provider != Provider::Codex {
            self.refresh_models(true, cx);
        }
        let mut any = false;
        for session in self.sessions.iter_mut().filter(|session| (session.info.provider == provider || (provider == Provider::Claude && session.info.provider.runs_claude_code())) && session.claude.is_some()) {
            session.stale = true;
            any = true;
        }
        any
    }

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
    /// when the settings allow it, and only once something answers at that address: what looked
    /// like a server announcing itself may be a file Claude printed (a README, the docs of
    /// `dev_server` itself), and a tab for it would stay empty. A server still starting gets a
    /// few seconds.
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
        cx.spawn(async move |this, cx| {
            let mut up = false;
            for attempt in 0..SERVER_PROBES {
                if attempt > 0 {
                    cx.background_executor().timer(SERVER_PROBE_EVERY).await;
                }
                let probe = url.clone();
                up = cx.background_spawn(async move { dev_server::answers(&probe, SERVER_PROBE_TIMEOUT) }).await;
                if up {
                    break;
                }
            }
            this.update(cx, |this, cx| {
                if up {
                    cx.emit(ClaudePanelEvent::OpenServer(url));
                } else if let Some(session) = this.session_mut(key) {
                    // a real announcement later in the turn may still open it
                    session.servers_opened.retain(|opened| !dev_server::same_server(opened, &url));
                }
            })
            .ok();
        })
        .detach();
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
            let old = &self.sessions[ix].info;
            let info = SessionInfo { title: old.title.clone(), full_title: old.full_title.clone(), ..info };
            let session = &mut self.sessions[ix];
            session.info = info;
            session.stale = false;
            session.input.update(cx, |input, cx| input.set_placeholder(input_placeholder(provider, false, false, false), window, cx));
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
            put_back(&session.input, draft, window, cx);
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
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if let Some(Item::Tools(group)) = session.items.get_mut(ix) {
            let open = !group.is_open();
            group.open = Some(open);
            // what was clicked stays in place instead of the end of the talk; scrolling back to
            // the end follows it again
            if open {
                session.list.pause_following_tail();
            }
            cx.notify();
        }
    }

    /// Shows or hides what a tool call was given and gave back, below its row.
    fn toggle_tool_details(&mut self, key: u64, ix: usize, row_ix: usize, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key) else {
            return;
        };
        if let Some(Item::Tools(group)) = session.items.get_mut(ix) {
            if let Some(row) = group.rows.get_mut(row_ix) {
                row.details_open = !row.details_open;
                // the clicked row stays in place, as in `toggle_tool_group`
                if row.details_open {
                    session.list.pause_following_tail();
                }
                cx.notify();
            }
        }
    }

    /// Folds the Changes card under an answer open or closed.
    fn toggle_changes(&mut self, key: u64, ix: usize, cx: &mut Context<Self>) {
        if let Some(Item::Changes { open, .. }) = self.session_mut(key).and_then(|session| session.items.get_mut(ix)) {
            *open = !*open;
            cx.notify();
        }
    }

    /// Unfolds a long sent prompt to its full text, or folds it back to the preview.
    fn toggle_user(&mut self, key: u64, ix: usize, cx: &mut Context<Self>) {
        if let Some(Item::User { expanded, .. }) = self.session_mut(key).and_then(|session| session.items.get_mut(ix)) {
            *expanded = !*expanded;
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
                    this.read_task_outputs(cx);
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

    /// A turn runs, or a subagent (perhaps one in the background, after its turn ended) runs or
    /// is about to leave its card: something has a clock that moves.
    fn needs_ticks(&self) -> bool {
        self.sessions.iter().any(|session| session.running || session.agents.need_ticks())
    }

    fn open_picker(&mut self, picker: Picker, open: bool, cx: &mut Context<Self>) {
        // A close may arrive after another picker opened (the click that opens one is the
        // click outside the other): it only closes its own.
        if open {
            self.permission_open = false;
            self.usage_open = false;
            self.provider_open = false;
            self.model_open = false;
            self.older_models = false;
        }
        match picker {
            Picker::Provider => {
                self.provider_open = open;
                if open {
                    self.refresh_agents(false, cx);
                }
            }
            Picker::Model => {
                self.model_open = open;
                if open {
                    self.refresh_models(false, cx);
                }
            }
            Picker::Permissions => self.permission_open = open,
            Picker::Usage => self.usage_open = open,
        }
        self.opened += u64::from(open);
        cx.notify();
    }
}

/// The popover pickers under the input.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Provider,
    Model,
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

/// Puts a prompt (back) in an empty input; typing and dictating go on at its end.
fn put_back(input: &Entity<TextareaState>, text: String, window: &mut Window, cx: &mut Context<ClaudePanel>) {
    let end = text.len();
    input.update(cx, |input, cx| {
        input.set_value(text, window, cx);
        input.set_selected_range(end..end, cx);
    });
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

/// The title before it was cut to fit a tab.
pub fn full_title(info: &SessionInfo) -> SharedString {
    info.full_title.clone().map_or_else(|| tab_title(info), SharedString::from)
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

pub(crate) fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Stops the agent of a session that was closed, and then reads what its turn changed when that
/// was `cut` off. Not on the UI thread: stopping a process can take a moment.
fn stop_closed(claude: Option<Arc<ClaudeSession>>, cut: Option<String>, cx: &App) {
    cx.background_spawn(async move {
        drop(claude);
        if let Some(id) = cut {
            turn_end::settle(Some(&id));
        }
    })
    .detach();
}

/// How [`ClaudePanel::request_end`] ends a session.
#[derive(Clone, Copy)]
enum End {
    /// Its tab closes.
    Close,
    /// A new session takes its tab.
    Restart,
}

impl End {
    fn run(self, panel: &mut ClaudePanel, key: u64, window: &mut Window, cx: &mut Context<ClaudePanel>) {
        match self {
            End::Close => panel.close(key, window, cx),
            End::Restart => panel.restart(key, window, cx),
        }
    }
}
