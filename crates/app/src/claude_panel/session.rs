//! A conversation's state: [`Session`] with its [`Item`]s, runs of tool calls ([`ToolGroup`],
//! [`ToolRow`]), queued prompts and attachments; how the CLI's events change it
//! ([`ClaudePanel::on_claude_event`]) and how a turn ends ([`end_turn`]).

use super::*;

/// One thing shown in a conversation.
pub(super) enum Item {
    User {
        text: SharedString,
        /// What was attached, as in the input: a click shows a picture or opens a file.
        attachments: Vec<Pending>,
        /// A long prompt folds to a preview; the user clicked "Show more" to see all of it.
        expanded: bool,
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
    /// Folded to its header ("3 files changed +12 −3") until clicked open (`open`).
    Changes {
        files: Vec<logic::ChangedFile>,
        open: bool,
        /// What git saw of it, once read; without it there is nothing to undo.
        undo: Option<undo::TurnChanges>,
        /// What Undo does not cover, a line each.
        notes: Vec<SharedString>,
    },
}

/// A run of tool calls with no text in between. Two or more fold behind one header line that
/// says what runs now, how long the run took and what it cost; a click opens it.
pub(super) struct ToolGroup {
    pub(super) rows: Vec<ToolRow>,
    pub(super) started: Instant,
    /// How long the run took, once text or the end of the turn closed it; `None` while open.
    /// `Duration::ZERO` for a run from an earlier session's history: its time is not known.
    pub(super) took: Option<Duration>,
    /// The tokens of the messages that asked for these calls.
    pub(super) input: u64,
    pub(super) output: u64,
    /// The user clicked the header: `Some(open)`. `None` is closed. A call waiting for Allow or
    /// Deny opens it regardless.
    pub(super) open: Option<bool>,
}

impl ToolGroup {
    pub(super) fn new(row: ToolRow) -> Self {
        ToolGroup { rows: vec![row], started: Instant::now(), took: None, input: 0, output: 0, open: None }
    }

    pub(super) fn running(&self) -> bool {
        self.rows.iter().any(|row| row.ok.is_none())
    }

    /// Folded unless the user clicked the header: it does not open and shut by itself as calls
    /// come and go (the header says it runs, and what). A call waiting for Allow or Deny opens it.
    pub(super) fn is_open(&self) -> bool {
        self.rows.iter().any(|row| row.pending_permission.is_some()) || self.open.unwrap_or(false)
    }

    /// How long it ran, or has been running.
    pub(super) fn elapsed(&self) -> Duration {
        self.took.unwrap_or_else(|| self.started.elapsed())
    }
}

/// Adds `row` to the run of calls at the end of `items`, or starts a run.
pub(super) fn push_tool_row(items: &mut Vec<Item>, row: ToolRow) {
    match items.last_mut() {
        Some(Item::Tools(group)) if group.took.is_none() => group.rows.push(row),
        _ => items.push(Item::Tools(ToolGroup::new(row))),
    }
}

/// A live call: one of a subagent goes with the run that holds the call that started it, even
/// when that run closed (text came, or the turn ended while the subagent works on in the
/// background); any other call goes as [`push_tool_row`] puts it.
pub(super) fn push_call_row(items: &mut Vec<Item>, row: ToolRow) {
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
pub(super) fn close_tool_group(items: &mut [Item]) {
    if let Some(Item::Tools(group)) = items.iter_mut().rev().find(|item| matches!(item, Item::Tools(_))) {
        if group.took.is_none() {
            group.took = Some(group.started.elapsed());
        }
    }
}

pub(super) struct ToolRow {
    /// The CLI's name of the tool ("Bash"), to match it with the tools a turn was denied.
    pub(super) name: String,
    pub(super) line: ToolLine,
    /// `None` while it runs.
    pub(super) ok: Option<bool>,
    /// It did not run because the permissions did not allow it, with nobody ever asked (a hard
    /// rule denied it, or it timed out unanswered). Distinct from `declined`: the user never saw
    /// this one.
    pub(super) denied: bool,
    /// Claude asked whether it may run this; waiting for the user to click Allow or Deny.
    pub(super) pending_permission: Option<PendingPermission>,
    /// The user clicked Deny on this call's permission prompt, or skipped its questions.
    pub(super) declined: bool,
    /// Its questions wait for the user: the request id of their [`questions::Asking`].
    pub(super) asking: Option<String>,
    /// Why it failed, one line, when `ok` is `Some(false)` and the CLI said why (not a permission
    /// denial, shown instead by `denied`/`declined`); `None` otherwise.
    pub(super) fail_reason: Option<String>,
    /// What the call was given, in full (the whole command, a subagent's prompt, the lines an
    /// edit changes); `None` when the row says it all.
    pub(super) detail: Option<String>,
    /// The full result (what the command printed, a subagent's report, the error); `None` while
    /// it runs and when it said nothing.
    pub(super) output: Option<String>,
    /// The user clicked the row to show its `detail` and `output` below it.
    pub(super) details_open: bool,
    /// When the call started; only meaningful while `ok` is `None`.
    pub(super) started: Instant,
    /// Its result shows what a command printed, so a server it announces counts.
    pub(super) shows_output: bool,
    /// The CLI's id of the call, which its result names; `None` for Codex and the history.
    pub(super) id: Option<String>,
    /// The id of the `Agent`/`Task` call whose subagent made this call; `None` for the
    /// conversation's own calls.
    pub(super) parent: Option<String>,
}

impl ToolRow {
    /// Whether a click can open the row: it has something to show below it.
    pub(super) fn has_details(&self) -> bool {
        self.detail.is_some() || self.output.is_some()
    }
}

/// A tool call waiting for the user to allow or deny it ([`ClaudeEvent::PermissionRequest`]),
/// kept on its [`ToolRow`] until answered.
pub(super) struct PendingPermission {
    pub(super) request_id: String,
    pub(super) input: serde_json::Value,
    /// The rules that would allow it from now on; empty when the agent offers none.
    pub(super) always: Vec<String>,
}

/// The user's answer to a [`PendingPermission`].
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Permit {
    Deny,
    Once,
    /// From now on, in this workspace.
    Always,
}

/// An attachment waiting in the input box.
#[derive(Clone)]
pub(super) struct Pending {
    pub(super) name: SharedString,
    pub(super) attachment: api::Attachment,
    /// The picture, for the chip of an image.
    pub(super) thumbnail: Option<Arc<Image>>,
    pub(super) is_dir: bool,
}

impl Pending {
    pub(super) fn new(name: SharedString, attachment: api::Attachment, is_dir: bool) -> Pending {
        let thumbnail = match &attachment {
            api::Attachment::Image { media_type, data, .. } => {
                image_format(media_type).map(|format| Arc::new(Image::from_bytes(format, data.to_vec())))
            }
            api::Attachment::File(_) => None,
        };
        Pending { name, attachment, thumbnail, is_dir }
    }
}

/// A prompt sent while a turn ran. It waits above the input and goes out by itself when the
/// turn ends well; until then it can be edited, removed, or sent at once (which stops the turn).
pub(super) struct Queued {
    /// Stable for the life of the panel; used in element ids.
    pub(super) id: u64,
    /// What will be sent. The input below only differs from it while it is being edited.
    pub(super) text: String,
    pub(super) attachments: Vec<Pending>,
    pub(super) input: Entity<TextareaState>,
    /// Being edited: it is not sent, and a turn that ends waits for it while it is first.
    pub(super) editing: bool,
    pub(super) _input_events: Subscription,
}

/// What the dot on a session tab says about a turn that ended while the tab was not in view.
/// Cleared when the session is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    /// Claude finished: green.
    Done,
    /// Claude cannot go on without the user (denied tool, login): amber.
    Attention,
    /// The turn ended with an error: red.
    Error,
}

/// One conversation: a session tab.
pub(super) struct Session {
    /// Stable for the life of the panel; used in element ids.
    pub(super) key: u64,
    pub(super) info: SessionInfo,
    pub(super) items: Vec<Item>,
    pub(super) input: Entity<TextareaState>,
    pub(super) attachments: Vec<Pending>,
    /// The CLI process of this conversation; started on the first send.
    pub(super) claude: Option<Arc<ClaudeSession>>,
    /// The settings changed since `claude` was started: start a new process before the next turn.
    pub(super) stale: bool,
    /// Reads the events of `claude`. Replaced (and so cancelled) with it.
    pub(super) events: Option<Task<()>>,
    pub(super) running: bool,
    /// Counts sends; tells a late answer of an earlier start apart.
    pub(super) turn: u64,
    pub(super) turn_started: Option<Instant>,
    /// When the last turn ended (Unix seconds).
    pub(super) ended: Option<u64>,
    /// The last turn ended while subagents or background commands it started ran on: the shell
    /// was told to stay quiet. When they have all ended and the turn the CLI then runs on its
    /// own is done, the shell is told the session finished (the sound and the notification).
    /// When the user's turn started.
    pub(super) quiet_since: Option<Instant>,
    /// The tokens the running turn cost so far (input, output).
    pub(super) turn_tokens: (u64, u64),
    /// The usage last heard for each message of the running turn, by message id: a later line
    /// of the same message replaces it.
    pub(super) message_tokens: HashMap<String, (u64, u64)>,
    /// Where in `items` the running turn starts (its user message).
    pub(super) turn_first_item: usize,
    /// The files before the running (or last) turn; `None` when they could not be read.
    pub(super) turn_before: Option<Snapshot>,
    /// They are being read, and the prompt waits for that.
    pub(super) preparing: bool,
    /// When that turn was sent.
    pub(super) turn_began: Instant,
    /// Something ran in it that can change files without naming them (a command).
    pub(super) ran_commands: bool,
    /// What other sessions of the ticket did meanwhile.
    pub(super) others: undo::Others,
    /// What the last turn changed is being read.
    pub(super) settling: Option<undo::Settling>,
    /// What the user undid since the agent last got a prompt, by turn.
    pub(super) undo_notes: Vec<(u64, String)>,
    /// The model the running turn was sent with; `None` is the CLI's default.
    pub(super) sent_model: Option<String>,
    /// The permission mode the running turn was sent with.
    pub(super) sent_mode: String,
    /// What the running turn was started with, until the CLI has taken it: put back into the
    /// input when the CLI could not be started.
    pub(super) unsent: Option<(String, Vec<Pending>)>,
    /// Prompts sent while a turn ran, first sent first.
    pub(super) queue: Vec<Queued>,
    /// The last turn was stopped or failed: the queue waits until a prompt is sent by hand (or
    /// "Send now" is clicked) and that turn ends well.
    pub(super) queue_paused: bool,
    /// The usage limit the last turn failed on, until the next prompt goes out.
    pub(super) limit: Option<LimitWait>,
    /// What the input says while it is empty.
    pub(super) placeholder: String,
    /// "Send now" was clicked on a queued prompt: it goes out as soon as the turn has stopped.
    pub(super) send_next: bool,
    /// The queue's list, which scrolls once it is long.
    pub(super) queue_scroll: ScrollHandle,
    /// Why Claude cannot go on without the user (the CLI is not logged in); told to the shell
    /// when the turn ends.
    pub(super) attention: Option<String>,
    pub(super) used_tools: bool,
    /// The running turn ran a command that starts a dev server: a local address in Claude's
    /// answer is that server.
    pub(super) server_command: bool,
    /// The dev servers the running turn opened in a browser tab, so each opens once.
    pub(super) servers_opened: Vec<String>,
    pub(super) stop_requested: bool,
    /// The dot on the tab for a turn that ended unseen.
    pub(super) mark: Option<Mark>,
    /// The text block that is being streamed.
    pub(super) streaming: Option<Entity<TextViewState>>,
    /// How full the context is; `None` until Claude answered in this window.
    pub(super) context: Option<ContextFill>,
    /// The conversation's rows: only those on screen are drawn. It keeps the end in view while
    /// it is there (`FollowMode::Tail`): scrolling away stops that, scrolling back starts it.
    pub(super) list: ListState,
    /// Which messages fade in when they are drawn.
    pub(super) entered: Entered,
    /// A session that came from the saved state or the history and whose earlier messages were
    /// not looked up yet.
    pub(super) needs_transcript: bool,
    /// Its subagents, for the card at the bottom right of the conversation.
    pub(super) agents: agents::Agents,
    /// The agent's own task list, for the card above the input ([`todos`](super::todos)).
    pub(super) todos: api::TodoList,
    /// That card shows only its header.
    pub(super) todos_folded: bool,
    /// Questions Claude waits on, for the card above the input: the first is shown, the others
    /// (a subagent can ask as well) wait for their turn.
    pub(super) asking: std::collections::VecDeque<questions::Asking>,
    pub(super) _input_events: Subscription,
}

/// A turn failed on a usage limit; it can go on once that starts over.
pub(super) struct LimitWait {
    /// "5-hour limit".
    pub(super) label: String,
    /// When it starts over, in Unix seconds.
    pub(super) resets_at: u64,
    /// The user asked to go on by itself at that moment.
    pub(super) go_on: bool,
    /// It has started over.
    pub(super) over: bool,
    /// Waits for that moment ([`ClaudePanel::wait_for_limit`]).
    pub(super) waiting: Task<()>,
}

/// Which messages fade in: each new one when it is first drawn, and those on screen when the
/// conversation is shown. One that comes into view later, as the user scrolls back, is just
/// there (the list draws only the rows on screen, so it would rise in again every time).
pub(super) struct Entered {
    /// When each message (row `None`) and each call row of a tool list was first drawn.
    shown: HashMap<(usize, Option<usize>), Instant>,
    /// The messages there were when the list was (re)built.
    before: usize,
    built: Instant,
}

impl Entered {
    pub(super) fn new(before: usize) -> Self {
        Entered { shown: HashMap::new(), before, built: Instant::now() }
    }

    /// Whether message `ix` (or call row `row` of its tool list), drawn now, fades in.
    pub(super) fn animate(&mut self, ix: usize, row: Option<usize>) -> bool {
        let now = Instant::now();
        let first = *self.shown.entry((ix, row)).or_insert(now);
        let fresh = ix >= self.before || first.duration_since(self.built) < ENTER_TIME * 2;
        // after its fade it looks the same without one
        fresh && now.duration_since(first) < ENTER_TIME * 2
    }
}

/// How long after its last turn a session keeps the Mac awake for the commands it left running, in
/// seconds: long enough for a build or a test run, while a dev server does not do so all night.
const AWAKE_FOR_COMMANDS: u64 = 60 * 60;
/// How far off the end of a usage limit may be to stay awake for it, in seconds: the 5-hour limit,
/// not the weekly one.
const AWAKE_FOR_LIMIT: u64 = 6 * 60 * 60;

/// What decides whether a session keeps the Mac awake.
#[derive(Clone, Copy, Default)]
struct Awake {
    /// A subagent runs.
    subagents: bool,
    /// A turn runs, the user's or one the CLI began.
    turn: bool,
    /// A call waits for the user.
    waits_for_user: bool,
    /// Commands or other tasks run on in the background.
    tasks: bool,
    /// Seconds since the last turn ended.
    idle: Option<u64>,
    /// Seconds until it goes on by itself after a usage limit.
    goes_on_in: Option<u64>,
}

impl Awake {
    fn needed(self) -> bool {
        // others may work on while one call waits for the user
        self.subagents
            || (self.turn && !self.waits_for_user)
            || (!self.turn && self.tasks && self.idle.is_some_and(|idle| idle < AWAKE_FOR_COMMANDS))
            || self.goes_on_in.is_some_and(|left| left < AWAKE_FOR_LIMIT)
    }
}

impl Session {
    /// The agent works, or will by itself soon: the Mac should not go to sleep now (`now` in Unix
    /// seconds). Not while all it does is wait for the user.
    pub(super) fn needs_awake(&self, now: u64) -> bool {
        let turn = self.running || self.agents.open_turns > 0;
        Awake {
            subagents: self.agents.running().any(|run| !run.shell),
            turn,
            waits_for_user: turn && self.waits_for_user(),
            tasks: self.agents.busy(),
            idle: self.ended.map(|ended| now.saturating_sub(ended)),
            goes_on_in: self.limit.as_ref().filter(|limit| limit.go_on).map(|limit| limit.resets_at.saturating_sub(now)),
        }
        .needed()
    }

    /// A call waits for the user: Allow or Deny, or the answer to a question.
    pub(super) fn waits_for_user(&self) -> bool {
        !self.asking.is_empty()
            || self.items.iter().rev().any(|item| match item {
                Item::Tools(group) => group.rows.iter().any(|row| row.pending_permission.is_some()),
                _ => false,
            })
    }

    /// What the session waits for, in words for the list of sessions.
    pub(super) fn waits_for(&self) -> Option<&'static str> {
        if !self.asking.is_empty() {
            return Some("Has a question");
        }
        let row = self.items.iter().rev().find_map(|item| match item {
            Item::Tools(group) => group.rows.iter().find(|row| row.pending_permission.is_some()),
            _ => None,
        })?;
        Some(match row.name.as_str() {
            "Bash" | "mcp__tandom__terminal_run" => "Wants to run a command",
            "mcp__tandom__terminal_input" => "Wants to answer a command",
            "mcp__tandom__terminal_stop" => "Wants to stop a command",
            "mcp__tandom__workspace_open" => "Wants to open a workspace",
            "mcp__tandom__workspace_close" => "Wants to close a workspace",
            "mcp__tandom__worktree_create" => "Wants to create a worktree",
            "mcp__tandom__worktree_finish" => "Wants to finish a worktree",
            "Edit" | "MultiEdit" | "NotebookEdit" | "Write" => "Wants to edit a file",
            _ => "Wants permission",
        })
    }

    /// The list again for `items` as they are now (after earlier messages were put before
    /// them), showing the end.
    pub(super) fn rebuild_list(&mut self) {
        self.list.reset(self.items.len() + 1);
        self.list.set_follow_mode(FollowMode::Tail);
        self.entered = Entered::new(self.items.len());
    }

    /// `items` changed in the middle: the rows at `at` became `now` others.
    pub(super) fn list_changed(&mut self, at: std::ops::Range<usize>, now: usize) {
        // a list that is behind catches up in `sync_list`
        if self.list.item_count() > at.end {
            self.list.splice(at, now);
        }
    }

    /// The list has a row per message and one more at the end (the running line, the room for
    /// the subagents card); called before each drawing. Messages are only added at the end;
    /// anything else rebuilds it.
    pub(super) fn sync_list(&mut self) {
        let (known, rows) = (self.list.item_count(), self.items.len() + 1);
        if known == rows {
            return;
        }
        if known == 0 || known > rows {
            self.rebuild_list();
        } else {
            // the end row and the new messages after the ones it has
            self.list.splice(known - 1..known, rows - known + 1);
        }
    }
}

impl ClaudePanel {
    /// Handles one event of session `key`'s CLI. Returns whether the panel must be drawn again:
    /// not for the frequent events of a session that is not shown (its streamed text, token
    /// counts, a subagent's progress), which change nothing on screen. The caller notifies.
    pub(super) fn on_claude_event(&mut self, key: u64, event: ClaudeEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // What a prompt can start with is known for the whole ticket, not only this session.
        let event = match event {
            ClaudeEvent::Commands(names) => {
                self.commands_reported(names, cx);
                return false;
            }
            event => event,
        };
        // Only some events need the folders or the settings: don't copy them for every token.
        let roots = match &event {
            ClaudeEvent::ToolUse { .. } | ClaudeEvent::PermissionRequest { .. } | ClaudeEvent::Questions { .. } => self.roots(),
            _ => Vec::new(),
        };
        let settings = match &event {
            ClaudeEvent::Error(_) | ClaudeEvent::Done { .. } => self.settings.clone(),
            _ => ClaudeSettings::default(),
        };
        let shown = self.sessions.get(self.active).is_some_and(|session| session.key == key);
        let redraw = shown
            || !matches!(
                event,
                ClaudeEvent::TextDelta(_)
                    | ClaudeEvent::Usage { .. }
                    | ClaudeEvent::ContextUsed { .. }
                    | ClaudeEvent::ContextWindow { .. }
                    | ClaudeEvent::AgentProgress { .. }
            );
        let Some(session) = self.session_mut(key) else {
            return false;
        };
        let mut sessions_changed = false;
        let mut ended: Option<TurnEnd> = None;
        // A tool call just asked for permission, or Claude asked a question: tell the shell so
        // it can notify.
        let mut needs_user: Option<ClaudePanelEvent> = None;
        // only a report of a background task is owed: see if its turn comes
        let mut await_report = false;
        let mut limit_hit: Option<(String, u64)> = None;
        // A dev server Claude started, to open in a browser tab.
        let mut server: Option<String> = None;
        // Web pages a command opened through Tandom's `open`, for browser tabs.
        let mut opened: Vec<String> = Vec::new();
        // What a tool call can do to the files, for the turns of the other sessions.
        let mut touches: Option<undo::Touches> = None;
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
            // the task card shows these calls; their results find no row and change nothing
            ClaudeEvent::ToolUse { name, .. } if api::is_todo_tool(&name) => session.streaming = None,
            ClaudeEvent::Todo(step) => {
                session.todos.apply(step);
            }
            ClaudeEvent::ToolUse { name, summary, id, parent, lines, detail } => {
                session.streaming = None;
                session.used_tools = true;
                if name == "Bash" && dev_server::starts_server(&summary) {
                    session.server_command = true;
                }
                let shows_output = dev_server::shows_command_output(&name, &summary);
                let line = logic::ToolLine { lines, ..logic::tool_line(&name, &summary, &roots) };
                touches = undo::Touches::of(&name, &line);
                session.ran_commands |= touches == Some(undo::Touches::Anything);
                let row = ToolRow {
                    name,
                    line,
                    ok: None,
                    denied: false,
                    pending_permission: None,
                    declined: false,
                    asking: None,
                    fail_reason: None,
                    detail,
                    output: None,
                    details_open: false,
                    started: Instant::now(),
                    shows_output,
                    id,
                    parent,
                };
                push_call_row(&mut session.items, row);
            }
            ClaudeEvent::PermissionRequest { request_id, tool_name, summary, input, tool_use_id, always } => {
                session.streaming = None;
                // What is asked, from the request itself: the card must never show another call
                // than the one that gets the permission.
                let line = logic::tool_line(&tool_name, &summary, &roots);
                let action = permission_summary(&line);
                let detail = api::tool_detail(&tool_name, &input);
                // the row of the call that asked, if its ToolUse already arrived (the expected
                // order); else a row of its own, so the ask is not silently lost
                match asking_row(&mut session.items, tool_use_id.as_deref(), |row| row.name == tool_name && row.line.detail == line.detail) {
                    Some(row) => {
                        row.line = ToolLine { lines: row.line.lines, ..line };
                        row.detail = detail;
                        row.pending_permission = Some(PendingPermission { request_id, input, always });
                    }
                    None => {
                        let shows_output = dev_server::shows_command_output(&tool_name, &summary);
                        let row = ToolRow {
                            name: tool_name,
                            line,
                            ok: None,
                            denied: false,
                            pending_permission: Some(PendingPermission { request_id, input, always }),
                            declined: false,
                            asking: None,
                            fail_reason: None,
                            detail,
                            output: None,
                            details_open: false,
                            started: Instant::now(),
                            shows_output,
                            id: tool_use_id,
                            parent: None,
                        };
                        push_tool_row(&mut session.items, row);
                    }
                }
                // Claude cannot go on without the user: say so at once, not only at turn's end.
                session.mark = Some(Mark::Attention);
                needs_user = Some(ClaudePanelEvent::NeedsPermission {
                    session: session.key,
                    provider: session.info.provider,
                    session_title: tab_title(&session.info).to_string(),
                    summary: action,
                });
            }
            ClaudeEvent::Questions { request_id, questions, input, tool_use_id } => {
                session.streaming = None;
                // the AskUserQuestion row, if its ToolUse already arrived (the expected order)
                match asking_row(&mut session.items, tool_use_id.as_deref(), |row| row.name == "AskUserQuestion") {
                    Some(row) => row.asking = Some(request_id.clone()),
                    None => {
                        let line = logic::tool_line("AskUserQuestion", &questions[0].question, &roots);
                        let row = ToolRow {
                            name: "AskUserQuestion".into(),
                            line,
                            ok: None,
                            denied: false,
                            pending_permission: None,
                            declined: false,
                            asking: Some(request_id.clone()),
                            fail_reason: None,
                            detail: None,
                            output: None,
                            details_open: false,
                            started: Instant::now(),
                            shows_output: false,
                            id: tool_use_id,
                            parent: None,
                        };
                        push_tool_row(&mut session.items, row);
                    }
                }
                needs_user = Some(ClaudePanelEvent::AsksQuestion {
                    session: session.key,
                    provider: session.info.provider,
                    session_title: tab_title(&session.info).to_string(),
                    question: questions[0].question.clone(),
                });
                let asking = questions::Asking::new(key, request_id, questions, input, window, cx);
                // take the keys at once, unless the user is in the middle of typing a message
                if shown && session.asking.is_empty() && session.input.read(cx).value().is_empty() {
                    asking.focus(window, cx);
                }
                session.asking.push_back(asking);
                session.mark = Some(Mark::Attention);
            }
            ClaudeEvent::ToolResult { ok, server_url, reason, output, id } => {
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
                    if let Some(request) = row.asking.take() {
                        session.asking.retain(|asking| asking.request_id != request);
                    }
                    row.fail_reason = reason;
                    row.output = output;
                    if row.shows_output {
                        server = server_url;
                    }
                }
            }
            ClaudeEvent::Error(message) => {
                session.streaming = None;
                if logic::login_needed(&message) {
                    session.attention = Some(logic::login_reason(session.info.provider));
                }
                let known = usage_limits(session.info.provider, cx).windows;
                limit_hit = logic::limit_hit(&message, &known, now_unix());
                // A Claude Code too old for the model refuses it only once the turn is under
                // way. Remember what it asked for, so the picker greys that model out from now
                // on instead of letting it be chosen into the same error again.
                if let Some(model) = session.sent_model.as_deref() {
                    api::note_cli_refused(model, &message);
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
                limits_changed(session.info.provider, cx);
                session.streaming = None;
                session.agents.turn_ended(ok);
                session.agents.turn_done();
                if session.running {
                    ended = Some(end_turn(session, &settings, ok, &denied_tools));
                } else {
                    // a turn the CLI ran on its own, after a background task ended
                    finish_open_tools(session);
                    ended = end_quiet(session, ok);
                }
                await_report = session.quiet_since.is_some() && session.agents.only_report_owed();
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
            ClaudeEvent::CommandStarted { task_id, description, tool_use_id } => {
                session.agents.command_started(task_id, description, tool_use_id);
            }
            ClaudeEvent::TurnBegan => session.agents.turn_began(),
            ClaudeEvent::ProcessReplaced => {
                // what the old process still ran went with it, and nobody waits for an answer
                session.agents.process_gone();
                finish_open_tools(session);
            }
            // handled above
            ClaudeEvent::Commands(_) => {}
            ClaudeEvent::BackgroundTasks(count) => session.agents.background_tasks(count),
            ClaudeEvent::AgentProgress { task_id, activity, tool_uses, tokens } => {
                session.agents.progress(&task_id, activity, tool_uses, tokens);
            }
            ClaudeEvent::AgentEnded { task_id, outcome, exit_code, report, output_file } => {
                if let Some(run) = session.agents.run_mut(&task_id) {
                    (run.exit_code, run.report, run.output_file) = (exit_code, report.map(SharedString::from), output_file);
                }
                if let Some(call) = session.agents.ended(&task_id, outcome) {
                    finish_agent_tools(session, &call, outcome == AgentOutcome::Completed);
                }
            }
            ClaudeEvent::OpenUrl(url) => opened.push(url),
            ClaudeEvent::RateLimits(windows) => {
                let known = cx.default_global::<ClaudeUsage>().limits.entry(session.info.provider).or_default();
                // a later event may name fewer windows: keep the others
                for window in windows {
                    match known.windows.iter_mut().find(|other| other.kind == window.kind) {
                        Some(other) => *other = window,
                        None => known.windows.push(window),
                    }
                }
                known.sort();
                known.heard_at = Some(now_unix());
            }
        }
        if let Some(url) = server {
            self.open_server(key, url, cx);
        }
        if let Some(touches) = touches {
            self.tell_others(key, &touches);
        }
        for url in opened {
            cx.emit(ClaudePanelEvent::OpenLink(url));
        }
        if sessions_changed {
            self.emit_sessions(cx);
        }
        if let Some(event) = needs_user {
            cx.emit(event);
        }
        if let Some((label, resets_at)) = limit_hit {
            self.wait_for_limit(key, label, resets_at, window, cx);
        }
        if let Some(end) = ended {
            self.emit_turn_end(end, cx);
            self.settle_turn(key, cx);
            self.send_from_queue(key, window, cx);
        }
        if await_report {
            self.await_report(key, window, cx);
        }
        // also of a panel that is not on screen: the title bar lists its tasks
        self.keep_ticking(cx);
        redraw
    }

    /// The turn of session `key` failed on a usage limit: waits until that starts over, then goes
    /// on when the user asked for it, else only says so.
    fn wait_for_limit(&mut self, key: u64, label: String, resets_at: u64, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = cx.spawn_in(window, async move |this, cx| {
            // in short steps by the clock on the wall: a timer stands still while the Mac sleeps
            loop {
                let left = (resets_at + LIMIT_MARGIN).saturating_sub(now_unix());
                if left == 0 {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(left.min(LIMIT_STEP))).await;
            }
            this.update_in(cx, |this, window, cx| {
                let Some(limit) = this.session_mut(key).and_then(|session| session.limit.as_mut()) else {
                    return;
                };
                limit.over = true;
                if limit.go_on {
                    this.continue_after_limit(key, window, cx);
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(session) = self.session_mut(key) {
            session.limit = Some(LimitWait { label, resets_at, go_on: false, over: false, waiting });
        }
    }

    /// Picks up the turn that a usage limit ended; the queue follows when it ends well.
    pub(super) fn continue_after_limit(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(key).filter(|session| !session.running) else {
            return;
        };
        if let Some(limit) = session.limit.take() {
            // this can be that very task
            limit.waiting.detach();
            self.dispatch(key, CONTINUE_PROMPT.to_string(), Vec::new(), window, cx);
        }
    }

    /// A background task ended and the CLI usually begins a turn of its own to report it, just
    /// after (or even before) the user's turn ended. When none has begun after [`REPORT_WAIT`],
    /// the report went into a turn that already ended: the session is done.
    fn await_report(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(REPORT_WAIT).await;
            this.update_in(cx, |this, window, cx| {
                let Some(session) = this.session_mut(key) else {
                    return;
                };
                if session.running || session.quiet_since.is_none() || !session.agents.only_report_owed() {
                    return;
                }
                session.agents.report_owed = false;
                if let Some(end) = end_quiet(session, true) {
                    this.emit_turn_end(end, cx);
                    this.settle_turn(key, cx);
                    this.send_from_queue(key, window, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

/// How long to wait for the turn the CLI runs to report a background task that ended.
const REPORT_WAIT: Duration = Duration::from_secs(3);

/// How long after a usage limit starts over to go on, in seconds: the clocks can differ a bit.
const LIMIT_MARGIN: u64 = 30;
/// How often to look at the clock while waiting for that, in seconds.
const LIMIT_STEP: u64 = 20;
/// The conversation has the prompt that failed already.
const CONTINUE_PROMPT: &str = "Continue where you left off.";

/// What the shell is told when a turn ends.
pub(super) struct TurnEnd {
    pub(super) files_touched: bool,
    /// `ClaudePanelEvent::TurnFinished`.
    pub(super) finished: ClaudePanelEvent,
}

/// Ends the running turn of `session`: unlocks it, closes its tool rows, adds the notes about a
/// stop and about denied tools, puts the dot on its tab and says what to tell the shell (which
/// plays the sound: it knows whether the session is in view). `ok` is what the CLI said about the turn; `denied_tools` the tools it was refused.
pub(super) fn end_turn(session: &mut Session, settings: &ClaudeSettings, ok: bool, denied_tools: &[String]) -> TurnEnd {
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
    session.ended = Some(now_unix());
    let started = session.turn_started.take();
    let took = started.map(|at| at.elapsed()).unwrap_or_default();
    // background subagents and commands that run on (the foreground ones ended), or a turn the
    // CLI runs, or will run, on its own to report one that ended
    let tasks_running = !stopped && session.agents.busy();
    // the next queued prompt goes out right after this (`send_from_queue`)
    let queue_goes_on = !session.queue_paused && session.queue.first().is_some_and(|queued| !queued.editing);
    session.quiet_since = if tasks_running { started.or_else(|| Some(Instant::now())) } else { None };
    let (input, output) = std::mem::take(&mut session.turn_tokens);
    session.message_tokens.clear();
    let changed = logic::changed_files(turn_calls(session).filter(|row| row.ok == Some(true)).map(|row| &row.line));
    if !changed.is_empty() {
        session.items.push(Item::Changes { files: changed, open: false, undo: None, notes: Vec::new() });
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
            tasks_running: tasks_running || queue_goes_on,
        },
    }
}

/// The tool calls of the running (or last) turn.
pub(super) fn turn_calls(session: &Session) -> impl Iterator<Item = &ToolRow> {
    session
        .items
        .iter()
        .skip(session.turn_first_item)
        .filter_map(|item| match item {
            Item::Tools(group) => Some(&group.rows),
            _ => None,
        })
        .flatten()
}

/// A turn the CLI ran on its own ended (or the process died) while the session was idle. When
/// the user's last turn ended with background tasks running and none runs any more, the whole
/// session is done now: tell the shell, as for a turn that ended.
pub(super) fn end_quiet(session: &mut Session, ok: bool) -> Option<TurnEnd> {
    if session.agents.busy() {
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

/// The one-line action a permission prompt is about, for the card above the input and the
/// notification ("Run npm install", "Edit src/foo.rs"). Just the verb when there is no detail.
fn permission_summary(line: &ToolLine) -> String {
    let detail = line.detail.trim();
    if detail.is_empty() {
        line.verb.clone()
    } else {
        format!("{} {}", line.verb, detail)
    }
}

/// A turn that ended leaves no tool row spinning: a call without a result did not finish.
/// Except the calls of a subagent that runs on in the background: their results come later,
/// and [`finish_agent_tools`] closes what is left of them when it ends.
pub(super) fn finish_open_tools(session: &mut Session) {
    close_tool_group(&mut session.items);
    // a reply to the questions would reach nobody either
    session.asking.clear();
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
                row.asking = None;
            }
        }
    }
}

/// The subagent started by call `call` ended: its calls that are still open get `ok`. The CLI
/// does not always print a background subagent's last lines after the turn is over, so a
/// subagent that completed is taken to have finished them.
pub(super) fn finish_agent_tools(session: &mut Session, call: &str, ok: bool) {
    for item in &mut session.items {
        if let Item::Tools(group) = item {
            for row in group.rows.iter_mut().filter(|row| row.ok.is_none() && row.parent.as_deref() == Some(call)) {
                row.ok = Some(ok);
                row.pending_permission = None;
                if let Some(request) = row.asking.take() {
                    session.asking.retain(|asking| asking.request_id != request);
                }
            }
        }
    }
}

/// The row of the call with this id.
pub(super) fn call_row<'a>(items: &'a [Item], id: &str) -> Option<&'a ToolRow> {
    items.iter().rev().find_map(|item| match item {
        Item::Tools(group) => group.rows.iter().find(|row| row.id.as_deref() == Some(id)),
        _ => None,
    })
}

/// The row of the call that asks the user something: the one with its id, else (an older CLI
/// that does not say which call it is) the latest open one that `is_same` and does not ask yet.
fn asking_row<'a>(items: &'a mut [Item], id: Option<&str>, is_same: impl Fn(&ToolRow) -> bool) -> Option<&'a mut ToolRow> {
    let wanted = |row: &ToolRow| {
        row.ok.is_none()
            && match id {
                Some(id) => row.id.as_deref() == Some(id),
                None => row.pending_permission.is_none() && row.asking.is_none() && is_same(row),
            }
    };
    items.iter_mut().rev().find_map(|item| match item {
        Item::Tools(group) => group.rows.iter_mut().rev().find(|row| wanted(row)),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{asking_row, logic, push_call_row, Awake, ToolRow, AWAKE_FOR_COMMANDS};

    fn row(name: &str, detail: &str, id: Option<&str>) -> ToolRow {
        ToolRow {
            name: name.into(),
            line: logic::tool_line(name, detail, &[]),
            ok: None,
            denied: false,
            pending_permission: None,
            declined: false,
            asking: None,
            fail_reason: None,
            detail: None,
            output: None,
            details_open: false,
            started: Instant::now(),
            shows_output: false,
            id: id.map(String::from),
            parent: None,
        }
    }

    /// Two calls at once: the permission of the first must not land on the second, or the user
    /// would allow another command than the card shows.
    #[test]
    fn the_mac_stays_awake_only_for_work() {
        let idle = Awake { idle: Some(60), ..Awake::default() };
        assert!(!Awake::default().needed() && !idle.needed());
        let turn = Awake { turn: true, tasks: true, ..idle };
        assert!(turn.needed());
        // it waits for the user, unless a subagent works on
        assert!(!Awake { waits_for_user: true, ..turn }.needed());
        assert!(Awake { waits_for_user: true, subagents: true, ..turn }.needed());
        // a build it left running, but not a dev server for ever
        assert!(Awake { tasks: true, ..idle }.needed());
        assert!(!Awake { tasks: true, idle: Some(AWAKE_FOR_COMMANDS), ..idle }.needed());
        // the 5-hour limit, not the weekly one
        assert!(Awake { goes_on_in: Some(5 * 3600), ..idle }.needed());
        assert!(!Awake { goes_on_in: Some(3 * 86400), ..idle }.needed());
    }

    #[test]
    fn a_question_goes_to_the_call_it_is_about() {
        let mut items = Vec::new();
        push_call_row(&mut items, row("Bash", "rm -rf build", Some("t1")));
        push_call_row(&mut items, row("Bash", "ls", Some("t2")));
        let id = |found: Option<&mut ToolRow>| found.and_then(|row| row.id.clone());
        assert_eq!(id(asking_row(&mut items, Some("t1"), |_| true)).as_deref(), Some("t1"));
        assert_eq!(id(asking_row(&mut items, Some("t3"), |_| true)), None);
        // without an id: the same call, and only when it is not asking already
        assert_eq!(id(asking_row(&mut items, None, |row| row.line.detail == "rm -rf build")).as_deref(), Some("t1"));
        asking_row(&mut items, Some("t1"), |_| true).unwrap().asking = Some("r1".into());
        assert_eq!(id(asking_row(&mut items, None, |row| row.line.detail == "rm -rf build")), None);
    }
}
