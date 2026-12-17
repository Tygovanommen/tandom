//! The Claude panel: several conversations per ticket, each with its own CLI session, a streamed
//! conversation view, an input with attachments, a model picker, history and settings.
//!
//! The shell creates one [`ClaudePanel`] per open ticket and listens to its
//! [`ClaudePanelEvent`]s; see `claude_contract.rs`. Everything that blocks (starting the CLI,
//! reading attachments and history) runs on the background executor.
//!
//! Testing hook: when the environment variable `WS_CLAUDE_CLI` holds a path, that program is run
//! instead of the `claude` on the PATH (`scripts/fake-claude.sh` is a scripted stand-in).

#[path = "claude_panel/logic.rs"]
mod logic;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::Popover,
    scroll::ScrollableElement as _,
    spinner::Spinner,
    switch::Switch,
    text::{TextView, TextViewState},
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _, WindowExt as _,
};
use gpui_kit::{prelude::FluentBuilder as _, *};
use ws_core::api::{
    self, ClaudeConnection, ClaudeEvent, ClaudeOptions, ClaudeSession, ClaudeSettings, PastSession, SessionInfo,
    TranscriptItem,
};

use crate::claude_contract::{AgentTask, ClaudePanelEvent, PanelContext};
use crate::theme;
use logic::{ToolKind, ToolLine, NEW_SESSION_TITLE};

// Tokens from docs/UI_BRIEF.md that theme.rs does not offer yet: move to theme.rs.
const INPUT_BG: u32 = 0x17181a; // move to theme.rs (input_bg)
const INPUT_BORDER: u32 = 0x393b40; // move to theme.rs (border of inputs)
const POPOVER_BORDER: u32 = 0x43454a; // move to theme.rs (border of popovers)
const CONTROL_BG: u32 = 0x393b40; // move to theme.rs (buttons inside a popover)
const HOVER: u32 = 0x26282c; // move to theme.rs (hover)
const TEXT_SOFT: u32 = 0xb4b8bf; // move to theme.rs (text_soft)
const ON_ACCENT: u32 = 0x1a1305; // move to theme.rs (on_accent)
const AMBER_TEXT: u32 = 0xf0b95a; // move to theme.rs (dirty / modified text)
const GREEN_TEXT: u32 = 0x73bd79; // move to theme.rs (added text)
const ERROR_TEXT: u32 = 0xf08a8a; // move to theme.rs (not in the brief: error text)
const ERROR_BG: u32 = 0x3a2224; // move to theme.rs (not in the brief: error row background)
const ERROR_BORDER: u32 = 0x6b3338; // move to theme.rs (not in the brief: error row border)

const UI_SIZE: Pixels = px(13.); // move to theme.rs (UI font size of the brief)
const SMALL_SIZE: Pixels = px(12.);
const ROW: Pixels = px(26.);
const SESSION_TAB_MAX: Pixels = px(150.);

/// Shown above the input when Enter is pressed while a turn runs.
const BUSY_NOTICE: &str = "Claude is still working. Wait for it or press Stop, then send.";

/// The paperclip of the Attach button. Drawn as an image, so that the panel needs no entry in
/// the shell's icon assets; the stroke colour is `TEXT_SOFT`.
const PAPERCLIP_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="52" height="52" viewBox="0 0 16 16" fill="none" stroke="#b4b8bf" stroke-width="1.4" stroke-linecap="round"><path d="M13 7.5l-5 5a3 3 0 01-4.2-4.2l5.5-5.5a2 2 0 012.8 2.8L6.7 11a1 1 0 01-1.4-1.4l4.5-4.5"/></svg>"##;

fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

/// One thing shown in a conversation.
enum Item {
    User { text: SharedString, attachments: Vec<SharedString> },
    /// A text block of the answer, rendered as Markdown. The entity is updated while it streams.
    Assistant(Entity<TextViewState>),
    /// Consecutive tool calls, shown as one bordered list.
    Tools(Vec<ToolRow>),
    Error(SharedString),
    /// A quiet line: "Stopped", "Resumed", denied tools.
    Note(SharedString),
}

struct ToolRow {
    line: ToolLine,
    /// `None` while it runs.
    ok: Option<bool>,
    /// When the call started; only meaningful while `ok` is `None`.
    started: Instant,
}

/// An attachment waiting in the input box.
struct Pending {
    name: SharedString,
    attachment: api::Attachment,
    /// The picture, for the chip of an image.
    thumbnail: Option<Arc<Image>>,
    is_dir: bool,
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
    used_tools: bool,
    stop_requested: bool,
    /// The text block that is being streamed.
    streaming: Option<Entity<TextViewState>>,
    scroll: ScrollHandle,
    /// Keep the end of the conversation in view.
    follow: bool,
    /// The user used the wheel: work out in the next render whether the end is still in view.
    check_follow: bool,
    /// A session that came from the saved state or the history and whose earlier messages were
    /// not looked up yet.
    needs_transcript: bool,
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
    history: Vec<PastSession>,
    history_loaded: bool,
    history_open: bool,
    settings_open: bool,
    /// A line above the input: why something was not attached, or that Claude is busy.
    notice: Option<SharedString>,
    pasted_images: usize,
    paperclip: Arc<Image>,
    tabs_scroll: ScrollHandle,
}

impl EventEmitter<ClaudePanelEvent> for ClaudePanel {}

impl ClaudePanel {
    pub fn new(ctx: PanelContext, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panel = ClaudePanel {
            settings: ctx.settings.clone(),
            sessions: Vec::new(),
            active: 0,
            next_key: 0,
            program: std::env::var_os("WS_CLAUDE_CLI").filter(|path| !path.is_empty()).map(PathBuf::from),
            history: Vec::new(),
            history_loaded: false,
            history_open: false,
            settings_open: false,
            notice: None,
            pasted_images: 0,
            paperclip: Arc::new(Image::from_bytes(ImageFormat::Svg, PAPERCLIP_SVG.to_vec())),
            tabs_scroll: ScrollHandle::new(),
            ctx,
        };
        for info in panel.ctx.sessions.clone() {
            let session = panel.make_session(info, window, cx);
            panel.sessions.push(session);
        }
        if panel.sessions.is_empty() {
            let info = SessionInfo { model: panel.settings.default_model.clone(), ..Default::default() };
            let session = panel.make_session(info, window, cx);
            panel.sessions.push(session);
        }
        panel.active = panel.ctx.active_session.filter(|ix| *ix < panel.sessions.len()).unwrap_or(0);
        panel.load_transcript_of_active(cx);
        panel
    }

    /// The shell calls this on every other open panel when one panel changed the settings.
    pub fn set_settings(&mut self, settings: ClaudeSettings, cx: &mut Context<Self>) {
        self.apply_settings(settings);
        cx.notify();
    }

    /// A turn is in progress in one of the sessions.
    pub fn is_running(&self) -> bool {
        self.sessions.iter().any(|session| session.running)
    }

    /// Subagents still running, over every session of this ticket.
    pub fn running_agent_tasks(&self) -> Vec<AgentTask> {
        self.sessions
            .iter()
            .flat_map(|session| session.items.iter())
            .filter_map(|item| match item {
                Item::Tools(rows) => Some(rows.iter()),
                _ => None,
            })
            .flatten()
            .filter(|row| row.ok.is_none() && row.line.verb == "Agent")
            .map(|row| AgentTask { label: row.line.detail.clone(), started: row.started })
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
                .placeholder("Ask Claude. Paste or drop files and images here")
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
            used_tools: false,
            stop_requested: false,
            streaming: None,
            scroll: ScrollHandle::new(),
            follow: true,
            check_follow: false,
            _input_events: input_events,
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
        let info = SessionInfo { model: self.settings.default_model.clone(), ..Default::default() };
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
        self.tabs_scroll.scroll_to_item(ix);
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
        let info = SessionInfo { id: Some(past.id), title, model: self.settings.default_model.clone() };
        let session = self.make_session(info, window, cx);
        self.sessions.push(session);
        self.select(self.sessions.len() - 1, window, cx);
    }

    fn request_close(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.iter().find(|session| session.key == key) else {
            return;
        };
        if !session.running {
            self.close(key, window, cx);
            return;
        }
        let title = tab_title(&session.info);
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            alert
                .title("Close this session?")
                .description(format!("Claude is still working in \"{title}\". Closing the session stops it."))
                .ok_text("Stop and close")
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
            let info = SessionInfo { model: self.settings.default_model.clone(), ..Default::default() };
            let session = self.make_session(info, window, cx);
            self.sessions.push(session);
        }
        let next = if ix < self.active || self.active >= self.sessions.len() { self.active.saturating_sub(1) } else { self.active };
        self.select(next.min(self.sessions.len() - 1), window, cx);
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
        let cwd = self.ctx.ticket_dir.clone();
        cx.spawn(async move |this, cx| {
            let transcript = cx.background_spawn(async move { api::load_past_transcript(&cwd, &id) }).await;
            this.update(cx, |this, cx| {
                let roots = this.roots();
                let Some(session) = this.session_mut(key) else {
                    return;
                };
                let note = if transcript.is_empty() {
                    "Resumed session. Earlier messages are not shown."
                } else {
                    "Resumed session. Earlier messages come from Claude Code's history."
                };
                let mut earlier = Vec::new();
                for item in transcript {
                    match item {
                        TranscriptItem::User(text) => earlier.push(Item::User { text: text.into(), attachments: Vec::new() }),
                        TranscriptItem::Assistant(text) => {
                            earlier.push(Item::Assistant(cx.new(|cx| TextViewState::markdown(&text, cx))))
                        }
                        TranscriptItem::Tool { name, summary, ok } => {
                            let row =
                                ToolRow { line: logic::tool_line(&name, &summary, &roots), ok: Some(ok), started: Instant::now() };
                            match earlier.last_mut() {
                                Some(Item::Tools(rows)) => rows.push(row),
                                _ => earlier.push(Item::Tools(vec![row])),
                            }
                        }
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
            .map(|(ix, dir)| (dir.clone(), self.ctx.repo_names.get(ix).cloned().unwrap_or_else(|| file_name(dir).to_string())))
            .collect();
        roots.push((self.ctx.ticket_dir.clone(), String::new()));
        roots
    }

    // -- sending -------------------------------------------------------------------------------

    fn options_for(&self, info: &SessionInfo) -> ClaudeOptions {
        ClaudeOptions {
            model: info.model.clone(),
            resume: info.id.clone(),
            add_dirs: self.ctx.add_dirs.clone(),
            permission_mode: Some(self.settings.permission_mode.clone()),
            connection: self.settings.connection,
            program: self.program.clone(),
        }
    }

    fn send(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.sessions.iter().position(|session| session.key == key) else {
            return;
        };
        let text = self.sessions[ix].input.read(cx).value().trim().to_string();
        if self.sessions[ix].running {
            // Nothing is queued: the text stays in the box.
            self.notice = Some(BUSY_NOTICE.into());
            cx.notify();
            return;
        }
        if text.is_empty() && self.sessions[ix].attachments.is_empty() {
            return;
        }
        self.notice = None;
        let options = self.options_for(&self.sessions[ix].info);
        let session = &mut self.sessions[ix];
        session.input.update(cx, |input, cx| input.set_value("", window, cx));
        let pending = std::mem::take(&mut session.attachments);
        let names: Vec<SharedString> = pending.iter().map(|p| p.name.clone()).collect();
        let attachments: Vec<api::Attachment> = pending.into_iter().map(|p| p.attachment).collect();

        let mut titled = false;
        if session.info.title.is_empty() {
            session.info.title = logic::title_from_prompt(&text, names.first().map(|name| name.as_ref()));
            titled = true;
        }
        session.items.push(Item::User { text: text.clone().into(), attachments: names });
        session.running = true;
        session.turn += 1;
        session.turn_started = Some(Instant::now());
        session.used_tools = false;
        session.stop_requested = false;
        session.streaming = None;
        session.follow = true;
        session.needs_transcript = false;

        // A live process whose options still hold: send at once.
        let live = session.claude.clone().filter(|claude| !session.stale && !claude.has_exited());
        if let Some(claude) = live {
            if let Err(message) = claude.send(&text, &attachments) {
                session.items.push(Item::Error(message.into()));
                session.running = false;
            }
        } else {
            self.start_and_send(key, options, text, attachments, cx);
        }
        if titled {
            self.tabs_scroll.scroll_to_item(ix);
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
        cx: &mut Context<Self>,
    ) {
        let cwd = self.ctx.ticket_dir.clone();
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let old = session.claude.take();
        session.stale = false;
        let turn = session.turn;
        let (tx, rx) = async_channel::unbounded::<ClaudeEvent>();
        session.events = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let alive = this.update(cx, |this, cx| this.on_claude_event(key, event, cx));
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.spawn(async move |this, cx| {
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
            this.update(cx, |this, cx| {
                let Some(session) = this.session_mut(key) else {
                    return; // closed meanwhile; dropping `started` stops the process
                };
                match started {
                    Ok(claude) => {
                        if session.turn == turn && session.stop_requested {
                            claude.stop();
                        }
                        session.claude = Some(Arc::new(claude));
                    }
                    Err(message) => {
                        if session.turn == turn {
                            session.items.push(Item::Error(message.into()));
                            session.running = false;
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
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

    fn on_claude_event(&mut self, key: u64, event: ClaudeEvent, cx: &mut Context<Self>) {
        let roots = self.roots();
        let settings = self.settings.clone();
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let mut sessions_changed = false;
        let mut files_touched = false;
        match event {
            ClaudeEvent::SessionStarted { session_id } => {
                if session.info.id.as_deref() != Some(session_id.as_str()) {
                    session.info.id = Some(session_id);
                    sessions_changed = true;
                }
            }
            // The replace rule: deltas build up one block, the complete text replaces it.
            ClaudeEvent::TextDelta(text) => {
                let block = match &session.streaming {
                    Some(block) => block.clone(),
                    None => {
                        let block = cx.new(|cx| TextViewState::markdown("", cx));
                        session.items.push(Item::Assistant(block.clone()));
                        session.streaming = Some(block.clone());
                        block
                    }
                };
                block.update(cx, |state, cx| state.push_str(&text, cx));
            }
            ClaudeEvent::Text(text) => match session.streaming.take() {
                Some(block) => block.update(cx, |state, cx| state.set_text(&text, cx)),
                None => session.items.push(Item::Assistant(cx.new(|cx| TextViewState::markdown(&text, cx)))),
            },
            ClaudeEvent::ToolUse { name, summary } => {
                session.streaming = None;
                session.used_tools = true;
                let row = ToolRow { line: logic::tool_line(&name, &summary, &roots), ok: None, started: Instant::now() };
                match session.items.last_mut() {
                    Some(Item::Tools(rows)) => rows.push(row),
                    _ => session.items.push(Item::Tools(vec![row])),
                }
            }
            ClaudeEvent::ToolResult { ok } => {
                // for the latest call that has no result yet
                let open = session.items.iter_mut().rev().find_map(|item| match item {
                    Item::Tools(rows) => rows.iter_mut().rev().find(|row| row.ok.is_none()),
                    _ => None,
                });
                if let Some(row) = open {
                    row.ok = Some(ok);
                }
            }
            ClaudeEvent::Error(message) => {
                session.streaming = None;
                session.items.push(Item::Error(message.into()));
                // No Done follows when the process died: unlock here, the next send starts a
                // new process that resumes the conversation.
                let died = session.claude.as_ref().is_some_and(|claude| claude.has_exited());
                if died {
                    session.running = false;
                    files_touched = session.used_tools;
                    finish_open_tools(session);
                    let dead = session.claude.take();
                    cx.background_spawn(async move { drop(dead) }).detach();
                }
            }
            ClaudeEvent::Done { denied_tools, .. } => {
                session.streaming = None;
                let was_running = session.running;
                session.running = false;
                finish_open_tools(session);
                let stopped = session.stop_requested;
                session.stop_requested = false;
                if stopped {
                    session.items.push(Item::Note("Stopped.".into()));
                }
                if !denied_tools.is_empty() {
                    let mode = logic::permission_label(&settings.permission_mode);
                    session.items.push(Item::Note(
                        format!(
                            "Claude was not allowed to use {}. Permissions are set to \"{mode}\"; change them in the settings (gear), or allow the tool in Claude Code's own settings.",
                            denied_tools.join(", ")
                        )
                        .into(),
                    ));
                }
                if was_running {
                    files_touched = session.used_tools;
                    let took = session.turn_started.take().map(|at| at.elapsed()).unwrap_or_default();
                    if let Some(sound) = logic::sound_for_turn(&settings, took, !denied_tools.is_empty(), stopped) {
                        api::play_sound(sound);
                    }
                }
            }
        }
        if !self.is_running() && self.notice.as_ref().is_some_and(|notice| notice.as_ref() == BUSY_NOTICE) {
            self.notice = None;
        }
        if sessions_changed {
            self.emit_sessions(cx);
        }
        if files_touched {
            cx.emit(ClaudePanelEvent::FilesTouched);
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
                        self.notice = Some(format!("Images of type {media_type} can not be attached (use PNG, JPEG, GIF or WebP).").into());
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
        let restart = settings.connection != self.settings.connection || settings.permission_mode != self.settings.permission_mode;
        self.settings = settings;
        if restart {
            // A running turn finishes with what it was started with.
            for session in &mut self.sessions {
                session.stale = session.claude.is_some();
            }
        }
    }

    fn change_settings(&mut self, change: impl FnOnce(&mut ClaudeSettings), cx: &mut Context<Self>) {
        let mut settings = self.settings.clone();
        change(&mut settings);
        if settings == self.settings {
            return;
        }
        self.apply_settings(settings.clone());
        cx.emit(ClaudePanelEvent::SettingsChanged(settings));
        cx.notify();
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

    fn open_history(&mut self, open: bool, cx: &mut Context<Self>) {
        self.history_open = open;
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

/// A turn that ended leaves no tool row spinning: a call without a result did not finish.
fn finish_open_tools(session: &mut Session) {
    for item in &mut session.items {
        if let Item::Tools(rows) = item {
            for row in rows.iter_mut().filter(|row| row.ok.is_none()) {
                row.ok = Some(false);
            }
        }
    }
}

fn file_name(path: &Path) -> SharedString {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned()).into()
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

impl Render for ClaudePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = hex(self.ctx.accent);
        if self.active >= self.sessions.len() {
            self.active = self.sessions.len().saturating_sub(1);
        }
        v_flex()
            .id("claude-panel")
            .size_full()
            .min_w_0()
            .bg(theme::panel())
            .text_color(theme::text())
            .text_size(UI_SIZE)
            .font_family(cx.theme().font_family.clone())
            .overflow_hidden()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.attach_paths(paths.paths().to_vec(), cx);
            }))
            .child(self.render_header(cx))
            .child(self.render_tabs(accent, cx))
            .child(self.render_conversation(cx))
            .child(self.render_input(accent, cx))
    }
}

impl ClaudePanel {
    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        h_flex()
            .h(px(36.))
            .flex_none()
            .gap_1()
            .pl_3()
            .pr(px(6.))
            .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("Claude"))
            .child(
                Popover::new("claude-history-popover")
                    .anchor(Anchor::TopRight)
                    .open(self.history_open)
                    .on_open_change(cx.listener(|this, open: &bool, _, cx| this.open_history(*open, cx)))
                    .trigger(Button::new("claude-history").ghost().small().label("History").text_color(hex(TEXT_SOFT)))
                    .p(px(6.))
                    .bg(theme::raised())
                    .border_color(hex(POPOVER_BORDER))
                    .child(self.render_history(cx)),
            )
            .child(
                Popover::new("claude-settings-popover")
                    .anchor(Anchor::TopRight)
                    .open(self.settings_open)
                    .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                        this.settings_open = *open;
                        cx.notify();
                    }))
                    .trigger(Button::new("claude-settings").ghost().small().icon(IconName::Settings).tooltip("Claude settings"))
                    .p(px(6.))
                    .bg(theme::raised())
                    .border_color(hex(POPOVER_BORDER))
                    .child(self.render_settings(view, cx)),
            )
    }

    fn render_history(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_unix();
        let rows = self.history.iter().enumerate().map(|(ix, past)| {
            let open = self.sessions.iter().any(|s| s.info.id.as_deref() == Some(past.id.as_str()));
            let chosen = past.clone();
            h_flex()
                .id(("claude-history-row", ix))
                .h(px(30.))
                .px_2()
                .gap_3()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|style| style.bg(hex(CONTROL_BG)))
                .child(div().flex_1().min_w_0().truncate().child(SharedString::from(past.title.clone())))
                .child(
                    div()
                        .flex_none()
                        .text_size(SMALL_SIZE)
                        .text_color(theme::muted())
                        .child(if open { "open".to_string() } else { logic::ago(now, past.modified_unix) }),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.open_past(chosen.clone(), window, cx)))
                .test_support()
        });
        let empty = if !self.history_loaded {
            Some("Looking for earlier sessions…")
        } else if self.history.is_empty() {
            Some("No earlier sessions of Claude Code in this ticket folder.")
        } else {
            None
        };
        v_flex()
            .w(px(320.))
            .child(popover_title("Earlier sessions in this ticket"))
            .when_some(empty, |list, text| list.child(div().px_2().py_1().text_color(theme::muted()).child(text)))
            .child(v_flex().id("claude-history-list").max_h(px(320.)).overflow_y_scroll().children(rows))
    }

    fn render_settings(&mut self, view: Entity<Self>, _cx: &mut Context<Self>) -> impl IntoElement {
        let accent = hex(self.ctx.accent);
        let settings = &self.settings;
        let connection_label = match settings.connection {
            ClaudeConnection::Login => "Claude Code login",
            ClaudeConnection::ApiKeyEnv => "API key from environment",
        };
        let key_missing = settings.connection == ClaudeConnection::ApiKeyEnv && !api::api_key_in_env();

        let connection = {
            let view = view.clone();
            let current = settings.connection;
            picker_button("claude-set-connection", connection_label).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                let choices = [
                    (ClaudeConnection::Login, "Claude Code login"),
                    (ClaudeConnection::ApiKeyEnv, "API key from environment"),
                ];
                choices.into_iter().fold(menu, |menu, (value, label)| {
                    menu.item(PopupMenuItem::new(label).checked(current == value).on_click(window.listener_for(
                        &view,
                        move |this: &mut ClaudePanel, _, _, cx| this.change_settings(|s| s.connection = value, cx),
                    )))
                })
            })
        };
        let model = {
            let view = view.clone();
            let current = settings.default_model.clone();
            picker_button("claude-set-model", logic::model_label(current.as_deref())).dropdown_menu_with_anchor(
                Anchor::TopRight,
                move |menu, window, _| {
                    api::claude_models().into_iter().fold(menu, |menu, choice| {
                        let id = choice.id.clone();
                        menu.item(PopupMenuItem::new(choice.label).checked(current == choice.id).on_click(window.listener_for(
                            &view,
                            move |this: &mut ClaudePanel, _, _, cx| {
                                let id = id.clone();
                                this.change_settings(|s| s.default_model = id, cx)
                            },
                        )))
                    })
                },
            )
        };
        let permissions = {
            let view = view.clone();
            let current = settings.permission_mode.clone();
            picker_button("claude-set-permissions", logic::permission_label(&current)).dropdown_menu_with_anchor(
                Anchor::TopRight,
                move |menu, window, _| {
                    api::claude_permission_modes().into_iter().fold(menu, |menu, choice| {
                        menu.item(PopupMenuItem::new(choice.label).checked(current == choice.id).on_click(window.listener_for(
                            &view,
                            move |this: &mut ClaudePanel, _, _, cx| {
                                this.change_settings(|s| s.permission_mode = choice.id.to_string(), cx)
                            },
                        )))
                    })
                },
            )
        };
        let permission_hint = api::claude_permission_modes()
            .into_iter()
            .find(|choice| choice.id == settings.permission_mode)
            .map(|choice| choice.hint)
            .unwrap_or("");
        let sound_done = {
            let view = view.clone();
            Switch::new("claude-set-sound-done").small().checked(settings.sound_done).color(accent).on_click(move |on: &bool, _, cx| {
                let on = *on;
                view.update(cx, |this, cx| this.change_settings(|s| s.sound_done = on, cx));
            })
        };
        let sound_question = {
            let view = view.clone();
            Switch::new("claude-set-sound-question").small().checked(settings.sound_question).color(accent).on_click(move |on: &bool, _, cx| {
                let on = *on;
                view.update(cx, |this, cx| this.change_settings(|s| s.sound_question = on, cx));
            })
        };

        v_flex()
            .w(px(300.))
            .text_size(UI_SIZE)
            .child(popover_title("Claude settings"))
            .child(settings_row("Connect with", connection))
            .when(key_missing, |list| {
                list.child(settings_hint("ANTHROPIC_API_KEY is not set in the app's environment. Start the app with it set, or use the Claude Code login.", hex(AMBER_TEXT)))
            })
            .child(settings_row("Default model", model))
            .child(settings_row("Permissions", permissions))
            .when(!permission_hint.is_empty(), |list| list.child(settings_hint(permission_hint, theme::muted())))
            .child(settings_row("Sound when done", sound_done))
            .child(settings_row("Sound on question", sound_question))
    }

    fn render_tabs(&mut self, accent: Hsla, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active;
        let tabs = self.sessions.iter().enumerate().map(|(ix, session)| {
            let key = session.key;
            let selected = ix == active;
            let group = SharedString::from(format!("claude-tab-{key}"));
            h_flex()
                .id(("claude-tab", key as usize))
                .group(group.clone())
                .relative()
                .flex_none()
                .h(ROW)
                .max_w(SESSION_TAB_MAX)
                .pl(px(10.))
                .pr(px(4.))
                .gap(px(4.))
                .rounded(px(6.))
                .overflow_hidden()
                .cursor_pointer()
                .when(selected, |tab| tab.bg(theme::raised()))
                .when(!selected, |tab| tab.text_color(hex(TEXT_SOFT)).hover(|style| style.bg(hex(HOVER))))
                .when(session.running, |tab| tab.child(div().flex_none().size(px(6.)).rounded_full().bg(accent)))
                .child(div().min_w_0().truncate().child(tab_title(&session.info)))
                .child(
                    h_flex()
                        .id(("claude-tab-close", key as usize))
                        .flex_none()
                        .size(px(16.))
                        .justify_center()
                        .rounded(px(4.))
                        .text_color(theme::muted())
                        .hover(|style| style.bg(hex(CONTROL_BG)).text_color(theme::text()))
                        .when(!selected, |close| close.invisible().group_hover(group, |style| style.visible()))
                        .child(Icon::new(IconName::Close).xsmall())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.request_close(key, window, cx);
                        }))
                        .test_support(),
                )
                .when(selected, |tab| tab.child(div().absolute().left_0().right_0().bottom_0().h(px(2.)).bg(accent)))
                .on_click(cx.listener(move |this, _, window, cx| this.select(ix, window, cx)))
                .test_support()
        });
        h_flex()
            .h(px(34.))
            .flex_none()
            .px(px(6.))
            .gap(px(2.))
            .border_b_1()
            .border_color(theme::border())
            .overflow_hidden()
            .child(
                h_flex()
                    .id("claude-tabs")
                    .min_w_0()
                    .flex_shrink(1.)
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .track_scroll(&self.tabs_scroll)
                    .children(tabs),
            )
            .child(
                Button::new("claude-new-session")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip("New session")
                    .on_click(cx.listener(|this, _, window, cx| this.new_session(window, cx))),
            )
    }

    fn render_conversation(&mut self, cx: &mut Context<Self>) -> AnyElement {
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
        if session.items.is_empty() && !session.running {
            return v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_1()
                .px_6()
                .text_color(theme::muted())
                .child(div().text_color(hex(TEXT_SOFT)).child("Ask Claude about this ticket"))
                .child(
                    div()
                        .text_size(SMALL_SIZE)
                        .text_center()
                        .child("It works in the ticket folder and can read and edit all of its repos."),
                )
                .into_any_element();
        }
        let items = session.items.iter().enumerate().map(|(ix, item)| render_item(key, ix, item, &mono));
        let running = session.running.then(|| {
            let label = if session.stop_requested { "Stopping…" } else { "Claude is working…" };
            h_flex()
                .gap_2()
                .text_color(theme::muted())
                .text_size(SMALL_SIZE)
                .child(Spinner::new().small().color(theme::muted()))
                .child(label)
        });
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
            .child(v_flex().p_3().pr(px(16.)).gap(px(10.)).children(items).children(running));
        div().flex_1().min_h_0().relative().child(chat).vertical_scrollbar(&scroll)
            .into_any_element()
    }

    fn render_input(&mut self, accent: Hsla, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let Some(session) = self.sessions.get(self.active) else {
            return div().into_any_element();
        };
        let key = session.key;
        let chips = session.attachments.iter().enumerate().map(|(ix, pending)| {
            let picture = match &pending.thumbnail {
                Some(image) => img(image.clone())
                    .size(px(18.))
                    .rounded(px(3.))
                    .object_fit(ObjectFit::Cover)
                    .flex_none()
                    .into_any_element(),
                None => Icon::new(if pending.is_dir { IconName::Folder } else { IconName::File })
                    .small()
                    .text_color(theme::muted())
                    .into_any_element(),
            };
            h_flex()
                .h(px(24.))
                .max_w(px(220.))
                .pl(if pending.thumbnail.is_some() { px(3.) } else { px(6.) })
                .pr(px(4.))
                .gap(px(6.))
                .rounded(px(5.))
                .bg(theme::raised())
                .child(picture)
                .child(div().min_w_0().truncate().child(pending.name.clone()))
                .child(
                    h_flex()
                        .id(("claude-chip-remove", ix))
                        .flex_none()
                        .size(px(16.))
                        .justify_center()
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(theme::muted())
                        .hover(|style| style.bg(hex(CONTROL_BG)).text_color(theme::text()))
                        .child(Icon::new(IconName::Close).xsmall())
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(key, ix, cx)))
                        .test_support(),
                )
        });
        let has_chips = !session.attachments.is_empty();

        let model = {
            let view = view.clone();
            let current = session.info.model.clone();
            Button::new("claude-model")
                .ghost()
                .xsmall()
                .label(logic::model_label(current.as_deref()))
                .dropdown_caret(true)
                .tooltip("Model for this session")
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, window, _| {
                    api::claude_models().into_iter().fold(menu, |menu, choice| {
                        let id = choice.id.clone();
                        menu.item(PopupMenuItem::new(choice.label).checked(current == choice.id).on_click(window.listener_for(
                            &view,
                            move |this: &mut ClaudePanel, _, _, cx| this.set_session_model(key, id.clone(), cx),
                        )))
                    })
                })
        };
        let action = if session.running {
            h_flex()
                .id("claude-stop")
                .h(px(24.))
                .px_3()
                .gap(px(6.))
                .rounded(px(5.))
                .cursor_pointer()
                .bg(hex(CONTROL_BG))
                .text_color(theme::text())
                .font_weight(FontWeight::SEMIBOLD)
                .hover(|style| style.opacity(0.85))
                .child(div().size(px(8.)).rounded(px(2.)).bg(hex(ERROR_TEXT)))
                .child("Stop")
                .on_click(cx.listener(move |this, _, _, cx| this.stop(key, cx)))
                .test_support()
                .into_any_element()
        } else {
            h_flex()
                .id("claude-send")
                .h(px(24.))
                .px_3()
                .rounded(px(5.))
                .cursor_pointer()
                .bg(accent)
                .text_color(hex(ON_ACCENT))
                .font_weight(FontWeight::SEMIBOLD)
                .hover(|style| style.opacity(0.9))
                .child("Send")
                .on_click(cx.listener(move |this, _, window, cx| this.send(key, window, cx)))
                .test_support()
                .into_any_element()
        };
        let paste_view = view.downgrade();

        v_flex()
            .flex_none()
            .mx_2()
            .mb_2()
            .border_1()
            .border_color(hex(INPUT_BORDER))
            .rounded(px(8.))
            .bg(hex(INPUT_BG))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(accent))
            .when_some(self.notice.clone(), |input, notice| {
                input.child(div().px(px(10.)).pt_2().text_size(SMALL_SIZE).text_color(hex(AMBER_TEXT)).child(notice))
            })
            .when(has_chips, |input| {
                input.child(h_flex().flex_wrap().gap(px(6.)).px_2().pt_2().text_size(SMALL_SIZE).children(chips))
            })
            .child(
                Textarea::new(&session.input)
                    .appearance(false)
                    .bordered(false)
                    .on_paste(move |item, _, cx| paste_view.update(cx, |this, cx| this.paste(item, cx)).unwrap_or(false)),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .px_2()
                    .py(px(6.))
                    .text_size(SMALL_SIZE)
                    .text_color(hex(TEXT_SOFT))
                    .child(
                        Button::new("claude-attach")
                            .ghost()
                            .xsmall()
                            .child(
                                h_flex()
                                    .gap(px(5.))
                                    .child(img(self.paperclip.clone()).size(px(13.)).flex_none())
                                    .child("Attach"),
                            )
                            .tooltip("Attach files or images")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx))),
                    )
                    .child(model)
                    .child(div().flex_1())
                    .child(action),
            )
            .into_any_element()
    }
}

fn popover_title(text: &'static str) -> impl IntoElement {
    div().px_2().pt_1().pb(px(6.)).text_size(SMALL_SIZE).text_color(hex(TEXT_SOFT)).child(text)
}

fn settings_row(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    h_flex().h(px(30.)).px_2().gap_3().justify_between().child(div().flex_none().child(label)).child(control)
}

fn settings_hint(text: &'static str, colour: Hsla) -> impl IntoElement {
    div().px_2().pb_1().text_size(SMALL_SIZE).text_color(colour).child(text)
}

/// The button of a choice in the settings popover: the current value and a chevron.
fn picker_button(id: &'static str, label: impl Into<SharedString>) -> Button {
    Button::new(id).small().label(label).dropdown_caret(true).bg(hex(CONTROL_BG))
}

fn render_item(key: u64, ix: usize, item: &Item, mono: &SharedString) -> AnyElement {
    match item {
        Item::User { text, attachments } => v_flex()
            .max_w(relative(0.86))
            .self_end()
            .px(px(10.))
            .py(px(7.))
            .gap_1()
            .rounded(px(8.))
            .bg(theme::raised())
            .when(!text.is_empty(), |bubble| bubble.child(div().child(text.clone())))
            .when(!attachments.is_empty(), |bubble| {
                bubble.child(
                    h_flex().flex_wrap().gap_1().text_size(SMALL_SIZE).text_color(hex(TEXT_SOFT)).font_family(mono.clone()).children(
                        attachments.iter().map(|name| {
                            h_flex()
                                .gap_1()
                                .child(Icon::new(IconName::File).xsmall().text_color(theme::muted()))
                                .child(name.clone())
                        }),
                    ),
                )
            })
            .into_any_element(),
        Item::Assistant(block) => div().w_full().min_w_0().child(TextView::new(block)).into_any_element(),
        Item::Tools(rows) => v_flex()
            .border_1()
            .border_color(theme::border())
            .rounded(px(6.))
            .text_size(SMALL_SIZE)
            .children(rows.iter().enumerate().map(|(row_ix, row)| {
                let failed = row.ok == Some(false);
                let verb_colour = match row.line.kind {
                    _ if failed => hex(ERROR_TEXT),
                    ToolKind::Edit => hex(AMBER_TEXT),
                    ToolKind::Create => hex(GREEN_TEXT),
                    ToolKind::Other => hex(TEXT_SOFT),
                };
                let trailing = if failed {
                    Some(div().flex_none().text_color(hex(ERROR_TEXT)).child("failed").into_any_element())
                } else if row.ok.is_none() {
                    Some(Spinner::new().xsmall().color(theme::muted()).into_any_element())
                } else if !row.line.repo.is_empty() {
                    Some(div().flex_none().text_color(theme::muted()).child(SharedString::from(row.line.repo.clone())).into_any_element())
                } else {
                    None
                };
                h_flex()
                    .id(SharedString::from(format!("claude-tool-{key}-{ix}-{row_ix}")))
                    .gap_2()
                    .px(px(10.))
                    .py(px(6.))
                    .when(row_ix > 0, |el| el.border_t_1().border_color(theme::border()))
                    .child(div().flex_none().min_w(px(46.)).text_color(verb_colour).child(SharedString::from(row.line.verb.clone())))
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
            }))
            .into_any_element(),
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
        Item::Note(text) => div().text_size(SMALL_SIZE).text_color(theme::muted()).child(text.clone()).into_any_element(),
    }
}
