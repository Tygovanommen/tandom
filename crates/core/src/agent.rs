//! The coding agents a session can run (Claude Code, Codex): which one, how to start it, what it
//! reports, and the pickers' choices. [`ClaudeSession`] runs any of them; the CLIs themselves are
//! driven by [`crate::claude`] (also for DeepSeek), [`crate::codex`] and [`crate::acp`] (the rest).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::state::{ClaudeConnection, McpServerConfig};
#[cfg(doc)]
use crate::{
    api::{list_past_sessions, load_past_transcript},
    model::{RepoKind, Ticket, TicketRepo},
    state::{ClaudeSettings, SessionInfo},
};

/// Which coding agent a session talks to. Each runs its own CLI with its own login; a
/// conversation stays with the provider it was started with.
///
/// To add an agent that speaks the Agent Client Protocol: a row in [`crate::acp::AGENTS`], a
/// variant here and its texts. For any other: a variant here and in [`Provider::ALL`], the match arms the compiler then
/// asks for (its texts below, [`models_for`], [`efforts_for`], [`permission_modes_for`],
/// [`ClaudeSession::start`]), a module that runs its CLI and gives [`ClaudeEvent`]s (as
/// [`crate::codex`]), and its mark in the app's assets (`provider_mark_path`). The settings page
/// and the panel's pickers list every agent in [`Provider::ALL`] by themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Provider {
    /// Anthropic's Claude Code CLI (`claude`).
    #[default]
    Claude,
    /// OpenAI's Codex CLI (`codex`), signed in with a ChatGPT account or an OpenAI API key.
    Codex,
    /// GitHub's Copilot CLI (`copilot`), through [`crate::acp`].
    Copilot,
    /// DeepSeek's models in Claude Code, see [`crate::deepseek`].
    #[serde(rename = "deepseek")]
    DeepSeek,
    /// Moonshot AI's Kimi Code (`kimi`), through [`crate::acp`].
    Kimi,
    /// Google's Antigravity CLI (`agy`), through [`crate::acp`].
    Antigravity,
}

/// The texts about a provider.
struct Texts {
    name: &'static str,
    cli_name: &'static str,
    vendor: &'static str,
    about: &'static str,
    sign_in: &'static str,
    not_found: &'static str,
}

impl Provider {
    /// Every provider, in the order the pickers list them.
    pub const ALL: [Provider; 6] =
        [Provider::Claude, Provider::Codex, Provider::Copilot, Provider::DeepSeek, Provider::Kimi, Provider::Antigravity];

    fn texts(self) -> Texts {
        match self {
            Provider::Claude => Texts {
                name: "Claude",
                cli_name: "Claude Code",
                vendor: "Anthropic",
                about: "Anthropic's Claude Code CLI, with your Claude subscription or an API key.",
                sign_in: "Run claude once in a terminal and use /login.",
                not_found: crate::claude::NOT_FOUND,
            },
            Provider::Codex => Texts {
                name: "Codex",
                cli_name: "Codex",
                vendor: "OpenAI",
                about: "OpenAI's Codex CLI, with your ChatGPT account. Install it, or use the copy in the ChatGPT app.",
                sign_in: "Run codex login once in a terminal.",
                not_found: crate::codex::NOT_FOUND,
            },
            Provider::Copilot => Texts {
                name: "Copilot",
                cli_name: "GitHub Copilot",
                vendor: "GitHub",
                about: "GitHub's Copilot CLI, with your Copilot subscription.",
                sign_in: "Run copilot login once in a terminal.",
                not_found: "GitHub Copilot CLI not found; install it (npm install -g @github/copilot), then run `copilot login` once",
            },
            Provider::DeepSeek => Texts {
                name: "DeepSeek",
                cli_name: "DeepSeek",
                vendor: "DeepSeek",
                about: "DeepSeek's models in the Claude Code CLI, with a DeepSeek API key.",
                sign_in: "Add export DEEPSEEK_API_KEY=... to your shell profile (~/.zshrc), then choose Check again in the agent menu.",
                not_found: "DeepSeek runs in the Claude Code CLI, which was not found; install Claude Code",
            },
            Provider::Kimi => Texts {
                name: "Kimi",
                cli_name: "Kimi Code",
                vendor: "Moonshot AI",
                about: "Moonshot AI's Kimi Code CLI, with your Kimi account.",
                sign_in: "Run kimi login once in a terminal.",
                not_found: "Kimi Code CLI not found; install it (npm install -g @moonshot-ai/kimi-code), then run `kimi login` once",
            },
            Provider::Antigravity => Texts {
                name: "Antigravity",
                cli_name: "Antigravity",
                vendor: "Google",
                about: "Google's Antigravity CLI, with your Google account.",
                sign_in: "Run agy login once in a terminal.",
                not_found: "Antigravity CLI not found; install it (antigravity.google/docs/cli), then run `agy login` once",
            },
        }
    }

    /// The short name: "Claude", "Codex".
    pub fn name(self) -> &'static str {
        self.texts().name
    }

    /// The CLI's name in texts about it: "Claude Code", "Codex".
    pub fn cli_name(self) -> &'static str {
        self.texts().cli_name
    }

    /// Who makes it: "Anthropic", "OpenAI".
    pub fn vendor(self) -> &'static str {
        self.texts().vendor
    }

    /// One line about the agent, for the settings.
    pub fn about(self) -> &'static str {
        self.texts().about
    }

    /// How to sign the CLI in, once.
    pub fn sign_in_hint(self) -> &'static str {
        self.texts().sign_in
    }

    /// The error when its CLI is not installed.
    pub fn not_found(self) -> String {
        self.texts().not_found.to_string()
    }

    /// The CLI it runs in, as installed on this computer.
    pub fn find_program(self) -> Option<PathBuf> {
        match self {
            Provider::Claude | Provider::DeepSeek => crate::env::find("claude"),
            Provider::Codex => crate::codex::find_program(),
            Provider::Copilot | Provider::Kimi | Provider::Antigravity => crate::env::find(crate::acp::agent(self)?.program),
        }
    }

    /// Whether Claude Code runs it: it then has Claude Code's commands, modes and efforts.
    pub fn runs_claude_code(self) -> bool {
        matches!(self, Provider::Claude | Provider::DeepSeek)
    }

    /// What its permission modes are called in the settings: "Permissions", "Sandbox".
    pub fn permission_title(self) -> &'static str {
        if self == Provider::Codex { "Sandbox" } else { "Permissions" }
    }

    /// One line about its permission modes.
    pub fn permission_about(self) -> String {
        match self {
            Provider::Codex => "Where Codex may write and run commands.".to_string(),
            _ => format!("What {} may do without asking first.", self.name()),
        }
    }

    /// One line about its effort levels.
    pub fn effort_about(self) -> String {
        format!("How hard {} thinks before answering.", self.name())
    }

    /// The permission mode a session runs with when nothing (valid) was chosen.
    pub fn default_permission_mode(self) -> &'static str {
        match self {
            Provider::Claude | Provider::DeepSeek => crate::claude::DEFAULT_PERMISSION_MODE,
            Provider::Codex => crate::codex::DEFAULT_SANDBOX,
            Provider::Copilot | Provider::Kimi | Provider::Antigravity => crate::acp::DEFAULT_MODE,
        }
    }

    /// Whether `mode` is one of this provider's permission modes.
    pub fn knows_permission_mode(self, mode: &str) -> bool {
        permission_modes_for(self).iter().any(|choice| choice.id == mode)
    }
}

/// One question of Claude's `AskUserQuestion` tool ([`ClaudeEvent::Questions`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The full question.
    pub question: String,
    /// A short label for it ("Commit"); may be empty.
    pub header: String,
    /// Claude's choices, usually 2 to 4. The user may also answer in their own words.
    pub options: Vec<QuestionOption>,
    /// Several options may be picked at once.
    pub multi_select: bool,
}

/// One choice of a [`Question`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    /// What picking it means; may be empty.
    pub description: String,
}

/// One step of a Claude turn, parsed from the CLI's stream-json output. Codex sessions give the
/// same events (see [`crate::codex`]); they never give `TextDelta`, and every turn of theirs
/// ends with `Done`, also after a crash.
///
/// How to show text: keep one "streaming" buffer per answer block. Append every [`TextDelta`]
/// to it; on [`Text`], replace the buffer with that text and close it (the next `TextDelta`
/// starts a new block). `ToolUse` and `Done` also close it. A turn that fails gives
/// `Error(reason)` and then `Done { ok: false, .. }`, in that order; a turn the user stopped
/// gives only `Done { ok: false, .. }`. An `Error` without a `Done` after it means the process
/// is gone (it crashed or could not be started): start a new session, with `resume`.
///
/// [`TextDelta`]: ClaudeEvent::TextDelta
/// [`Text`]: ClaudeEvent::Text
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeEvent {
    /// The CLI reported its session id; store it to resume later. Emitted at once when the
    /// session was started with `resume` (then `model` is `None`: the CLI has not spoken yet),
    /// else when the CLI reports it (possibly only after the first `send`).
    ///
    /// `model` is the full id of the model the session runs on, from the `model` field of the
    /// CLI's `system`/`init` line (e.g. `claude-opus-5-5`, possibly with a date or a `[1m]`
    /// tag); `None` when the CLI did not name one. The event is emitted again, with the same
    /// id, when the CLI names a model for the first time or names another one (after
    /// [`ClaudeSession::set_model`], or when the user's default changed). Otherwise it is not
    /// repeated for later turns.
    SessionStarted { session_id: String, model: Option<String> },
    /// A piece of the answer while it streams. Append to the current block.
    TextDelta(String),
    /// A complete assistant text block. Replaces the deltas received for it.
    Text(String),
    /// Claude calls a tool. `summary` is one line, e.g. the file path or the command; empty for
    /// tools without a rule. `id` is the call's own id, which its [`ToolResult`] names; `parent`
    /// the id of the `Agent`/`Task` call whose subagent made it, `None` for the main
    /// conversation's own calls. Both `None` for Codex. `lines`: for a call that edits or
    /// writes a file, the lines it adds and removes, read from its input (a `Write` counts every
    /// line it writes as added); `None` for other tools and for Codex. `detail`: what the call
    /// was given in full, over several lines (the whole command, a subagent's prompt, the lines
    /// an edit changes), for the user to open; `None` when `summary` says it all.
    ///
    /// [`ToolResult`]: ClaudeEvent::ToolResult
    ToolUse { name: String, summary: String, id: Option<String>, parent: Option<String>, lines: Option<(u32, u32)>, detail: Option<String> },
    /// Claude asked whether it may use a tool and is waiting for an answer (the CLI's
    /// `can_use_tool` control request; see the "Permissions" section of the `claude` module
    /// docs). Answer with [`ClaudeSession::respond_permission`]. `summary` is built the same way
    /// as [`ToolUse`]'s; `input` is the tool's raw input, sent back unchanged on allow. Only sent
    /// for Claude Code: Codex always runs non-interactively (`approval_policy="never"`, see the
    /// `codex` module docs) and never asks.
    /// `tool_use_id` is the id of the call it is about ([`ClaudeEvent::ToolUse`]): of calls made
    /// side by side any may be the one that asks.
    /// `always`: the rules that would allow it from now on ([`crate::rules`]); empty when there are none to offer.
    PermissionRequest { request_id: String, tool_use_id: Option<String>, tool_name: String, summary: String, input: Value, always: Vec<String> },
    /// Claude asks the user questions (its `AskUserQuestion` tool, which arrives as a
    /// `can_use_tool` request like [`PermissionRequest`](ClaudeEvent::PermissionRequest)) and
    /// waits for the answers. Answer with [`ClaudeSession::answer_questions`]; `input` is the
    /// tool's raw input, sent back with the answers. `questions` is never empty. Only sent for
    /// Claude Code.
    Questions { request_id: String, tool_use_id: Option<String>, questions: Vec<Question>, input: Value },
    /// The CLI process was replaced by a new one that resumes the conversation (other settings
    /// were chosen, or a stop had to kill it): what the old one ran in the background is gone.
    ProcessReplaced,
    /// A tool call finished. `ok` false: it failed or was not allowed. `server_url`:
    /// a local address its output announces a server on ("Local: http://localhost:5173/", see
    /// [`crate::dev_server::announced_url`]); only meaningful for tools that show a command's
    /// output ([`crate::dev_server::shows_command_output`]). `reason`: one line of why it failed,
    /// when `ok` is false and the CLI said why (its `tool_result`'s own text, not a permission
    /// denial, which is reported separately through [`Done`](ClaudeEvent::Done)'s
    /// `denied_tools`); `None` when it succeeded or said nothing. `output`: the full text of the
    /// call's result (what the command printed, a subagent's report, the error message), kept
    /// over several lines so the user can read it, the middle left out when it is very long;
    /// `None` when it said nothing. `reason` is always `None` for Codex. `id`: the [`ToolUse`]'s `id` it answers; `None`
    /// for Codex, whose results answer the latest calls in order.
    ///
    /// [`ToolUse`]: ClaudeEvent::ToolUse
    ToolResult { ok: bool, server_url: Option<String>, reason: Option<String>, output: Option<String>, id: Option<String> },
    /// A command asked for a web page through Tandom's own `open` (see [`crate::browser_shim`]):
    /// show `0` in a browser tab. Comes right after the [`ToolResult`](ClaudeEvent::ToolResult)
    /// of that command, once per address. macOS only.
    OpenUrl(String),
    /// The turn ended. A new prompt can be sent. `ok` false: it failed (an `Error` came just
    /// before) or was stopped. `denied_tools`: names of the tools Claude wanted to use in this
    /// turn but was not allowed to (the CLI's `permission_denials`), each once; usually empty.
    Done { ok: bool, cost_usd: Option<f64>, denied_tools: Vec<String> },
    /// The reason a turn failed (a `Done` follows), or the process crashed (no `Done` follows).
    Error(String),
    /// How full the conversation's context is after Claude's latest message: its input
    /// (cached or not) plus its output, in tokens. `model` is the full id the message came from
    /// (match it with [`ContextWindow`](ClaudeEvent::ContextWindow)). Sent with every message of
    /// the main conversation, not for subagents.
    ContextUsed { model: Option<String>, tokens: u64 },
    /// The tokens one API message cost: `input` counts everything read (new, written to the
    /// cache, read from the cache), `output` what was written. For Claude, sent with every
    /// assistant line, subagents' too; the CLI prints one line per content block of a message,
    /// each with that message's usage so far, so a line with the `message_id` of the previous
    /// one replaces it rather than adding to it. For Codex, sent once per turn (with no id),
    /// just before its `Done`.
    Usage { message_id: Option<String>, input: u64, output: u64 },
    /// How many tokens fit in the context of `model` (full id), from the CLI's per-model usage
    /// at the end of a turn (`modelUsage[..].contextWindow`). One per model the turn used, before
    /// its `Done`.
    ContextWindow { model: String, tokens: u64 },
    /// The account's usage limits as the CLI last heard them from the API (its
    /// `rate_limit_event`). Only sent when it names at least one window, and only by Claude Code;
    /// the other agents are asked, see [`crate::limits`].
    RateLimits(Vec<RateWindow>),
    /// A subagent started (an `Agent`/`Task` call; the CLI's `system`/`task_started` line with
    /// `task_type` `local_agent`). `task_id` names it in the events that follow. `description`
    /// is the one the tool was given; `kind` its `subagent_type` ("Explore"), when named;
    /// `background` whether it runs on after its tool call returned (`run_in_background`).
    /// `tool_use_id` the id of the `Agent`/`Task` call that started it: the `parent` of the
    /// [`ToolUse`](ClaudeEvent::ToolUse)s it makes. Only sent by Claude Code.
    AgentStarted { task_id: String, description: String, kind: Option<String>, background: bool, tool_use_id: Option<String> },
    /// A shell command started in the background (a `Bash` call with `run_in_background`; the
    /// CLI's `task_started` line with `task_type` `local_bash` and `is_backgrounded`).
    /// `description` is the one the call was given ("Build the release app"). It ends with an
    /// [`AgentEnded`](ClaudeEvent::AgentEnded) of the same `task_id`. `tool_use_id` is the id of
    /// the `Bash` call. Only sent by Claude Code.
    CommandStarted { task_id: String, description: String, tool_use_id: Option<String> },
    /// What a running subagent does now (`system`/`task_progress`): `activity` is the step it
    /// is on ("Pause for 4 seconds"), `tool_uses` and `tokens` its totals so far. A `task_id`
    /// that was never started (a shell of a subagent) is to be ignored.
    AgentProgress { task_id: String, activity: Option<String>, tool_uses: Option<u64>, tokens: Option<u64> },
    /// A subagent or background command finished (`system`/`task_notification`). Also sent for
    /// other tasks: ignore a `task_id` no `AgentStarted` or `CommandStarted` named. `exit_code`
    /// is a command's, when the CLI names it; `report` what a subagent answered, over several
    /// lines; `output_file` where the CLI wrote what the task printed (for a command its plain
    /// output, for a subagent its transcript).
    AgentEnded { task_id: String, outcome: AgentOutcome, exit_code: Option<i64>, report: Option<String>, output_file: Option<PathBuf> },
    /// The CLI began a turn (its `system`/`init` line, printed at the start of every turn): one
    /// the user sent, or one it runs on its own to report a background task that ended. Its
    /// [`Done`](ClaudeEvent::Done) follows. Only sent by Claude Code.
    TurnBegan,
    /// How many tasks of the session run in the background now: subagents, shell commands,
    /// monitors and the rest (`system`/`background_tasks_changed`, sent whenever that list
    /// changes). When one ends, the CLI runs a turn of its own to report it. Only sent by
    /// Claude Code.
    BackgroundTasks(usize),
    /// What can be typed after a `/` in a prompt of this session, without the `/`: the skills
    /// and commands the CLI loaded (its own, the user's, the project's, those of plugins), from
    /// the `slash_commands` of its `system`/`init` line, without the ones it says only work in a
    /// terminal (`terminal_slash_commands`). Sent with every `init` that has the list, so again
    /// at each turn. Only sent by Claude Code.
    Commands(Vec<String>),
    /// The agent changed its own task list (see [`crate::todos`]): apply the step to the
    /// conversation's [`TodoList`](crate::todos::TodoList). Only for the main conversation, not
    /// for the lists subagents keep.
    Todo(crate::todos::TodoStep),
}

/// How a subagent or background command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentOutcome {
    Completed,
    Failed,
    Stopped,
}

/// One usage limit of the account, e.g. the five-hour or the weekly one.
#[derive(Debug, Clone, PartialEq)]
pub struct RateWindow {
    /// The CLI's name: `five_hour`, `seven_day`, or another one (e.g. `seven_day_opus`). The same
    /// names, and `month`, for the other agents (see [`crate::limits`]).
    pub kind: String,
    /// How much of it is used, 0.0 to 1.0; `None` when not reported.
    pub utilization: Option<f64>,
    /// When it starts over, in Unix seconds.
    pub resets_at: Option<u64>,
    /// `allowed`, `allowed_warning`, `rejected`, or `None` when not reported.
    pub status: Option<String>,
}

/// How to start a [`ClaudeSession`]. The flags named below are Claude's; for
/// [`Provider::Codex`] the same fields become `-m`, `model_reasoning_effort`, `resume`,
/// `--add-dir` and `-s` (the sandbox, one of [`codex_permission_modes`]); `connection` is
/// Claude's only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeOptions {
    /// Which CLI runs the conversation.
    pub provider: Provider,
    /// `--model`: an alias or full model name, see [`crate::claude_models`]. `None` is the CLI's default.
    pub model: Option<String>,
    /// `--effort`: one of [`claude_efforts`]. `None`, or a level that is not offered there, is
    /// the CLI's default (no `--effort`).
    pub effort: Option<String>,
    /// `--resume`: the id of the conversation to continue ([`SessionInfo::id`],
    /// [`PastSession::id`]). `None` starts a new conversation.
    pub resume: Option<String>,
    /// `--add-dir` for each: folders outside `cwd` Claude may work in, e.g. the
    /// [`TicketRepo::dir`] of repos that are [`RepoKind::Attached`] (they live in `main`).
    pub add_dirs: Vec<PathBuf>,
    /// `--permission-mode`: one of [`claude_permission_modes`]. `None`, or a value that is not
    /// offered there, gives `acceptEdits`.
    pub permission_mode: Option<String>,
    /// How the CLI signs in. With [`ClaudeConnection::Login`] (the default) the CLI is started
    /// without `ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN` in its environment, so that its
    /// own login (the subscription) is used even when the app was started with a key set.
    pub connection: ClaudeConnection,
    /// The CLI to run instead of the `claude` (or `codex`) found on the PATH (tests and demos
    /// point this at a fake). `None` is the normal lookup.
    pub program: Option<PathBuf>,
    /// [`ClaudeSettings::general_instructions`] joined with the workspace's project instructions,
    /// already resolved by the caller; `None` or empty adds nothing. Claude:
    /// `--append-system-prompt`; Codex: prepended to the prompt text.
    pub system_prompt_addition: Option<String>,
    /// MCP servers to add to the session, already filtered to the enabled ones.
    pub mcp_servers: Vec<McpServerConfig>,
    /// What it may do without asking, and which helpers and skills it may not use; Claude Code only.
    pub rules: crate::rules::Rules,
}

/// One entry of the permissions picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionChoice {
    /// The value for [`ClaudeOptions::permission_mode`] / [`ClaudeSettings::permission_mode`].
    pub id: &'static str,
    /// What to show.
    pub label: &'static str,
    /// One line saying what it means.
    pub hint: &'static str,
}

/// The permission modes offered in the settings and per session, named as `claude --help`
/// (v2.1.332) names them: `acceptEdits`, `plan`, `manual`, `auto`, `bypassPermissions`. The CLI
/// runs without a terminal, so nothing can be asked: a call that needs approval in the chosen
/// mode is denied and reported in `Done { denied_tools, .. }`. `bypassPermissions` ("Full
/// access") runs everything without asking; checked with a real CLI, it needs no other flag in
/// `-p` mode.
pub fn claude_permission_modes() -> Vec<PermissionChoice> {
    vec![
        PermissionChoice { id: "acceptEdits", label: "Accept edits", hint: "Edits files without asking" },
        PermissionChoice { id: "plan", label: "Plan only", hint: "Reads and plans, changes nothing" },
        PermissionChoice { id: "manual", label: "Manual", hint: "Denies what would need approval" },
        PermissionChoice {
            id: "auto",
            label: "Auto",
            hint: "Claude Code decides per action, denies risky ones",
        },
        PermissionChoice {
            id: crate::claude::FULL_ACCESS_MODE,
            label: "Full access",
            hint: "Runs every tool without asking, including shell commands",
        },
    ]
}

/// The sandbox modes offered for Codex sessions, as `codex exec -s` names them (codex-cli
/// 0.177.4). Whatever the mode, nobody can approve anything during a `codex exec` run: what the
/// sandbox does not allow fails, and Codex is told so.
pub fn codex_permission_modes() -> Vec<PermissionChoice> {
    vec![
        PermissionChoice {
            id: "workspace-write",
            label: "Workspace",
            hint: "Edits files in the worktree's repos; commands run in a sandbox",
        },
        PermissionChoice { id: "read-only", label: "Read only", hint: "Reads and answers, changes nothing" },
        PermissionChoice {
            id: crate::codex::FULL_ACCESS_MODE,
            label: "Full access",
            hint: "No sandbox: runs any command, anywhere, including the network",
        },
    ]
}

/// The permission modes of every agent [`crate::acp`] runs. Tandom answers what the agent asks,
/// so they mean the same for each.
pub fn acp_permission_modes() -> Vec<PermissionChoice> {
    vec![
        PermissionChoice { id: crate::acp::EDITS_MODE, label: "Accept edits", hint: "Edits files in the worktree without asking, asks for the rest" },
        PermissionChoice { id: crate::acp::ASK_MODE, label: "Ask first", hint: "Asks before it edits files or runs commands" },
        PermissionChoice { id: crate::acp::PLAN_MODE, label: "Plan only", hint: "Reads and plans, changes nothing" },
        PermissionChoice { id: crate::acp::FULL_ACCESS_MODE, label: "Full access", hint: "Runs every tool without asking, including shell commands" },
    ]
}

/// The permission modes of `provider`'s sessions.
pub fn permission_modes_for(provider: Provider) -> Vec<PermissionChoice> {
    match provider {
        Provider::Claude | Provider::DeepSeek => claude_permission_modes(),
        Provider::Codex => codex_permission_modes(),
        Provider::Copilot | Provider::Kimi | Provider::Antigravity => acp_permission_modes(),
    }
}

/// *instant*. True for the modes that run every tool without asking or sandbox
/// (`bypassPermissions`, Codex's `danger-full-access`).
pub fn is_full_access(mode: &str) -> bool {
    crate::claude::permission_mode_arg(Some(mode)) == crate::claude::FULL_ACCESS_MODE
        || [crate::codex::FULL_ACCESS_MODE, crate::acp::FULL_ACCESS_MODE].contains(&mode.trim())
}

/// One entry of the effort picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffortChoice {
    /// The value for [`ClaudeOptions::effort`] / [`ClaudeSession::set_effort`]; `None` is
    /// "Default".
    pub id: Option<String>,
    /// What to show.
    pub label: String,
}

/// The efforts offered in the picker: "Default" (no `--effort`, the CLI's own setting) and the
/// levels `claude --help` (v2.1.332) lists, lowest first: low, medium, high, xhigh, max.
pub fn claude_efforts() -> Vec<EffortChoice> {
    let level = |id: &str, label: &str| EffortChoice { id: Some(id.to_string()), label: label.to_string() };
    vec![
        EffortChoice { id: None, label: "Default".to_string() },
        level("low", "Low"),
        level("medium", "Medium"),
        level("high", "High"),
        level("xhigh", "Extra high"),
        level("max", "Max"),
    ]
}

/// The efforts offered for `provider`'s sessions. Codex's reasoning levels have the same names
/// as Claude's efforts (codex-cli 0.177.4 lists low, medium, high, xhigh and max).
pub fn efforts_for(provider: Provider) -> Vec<EffortChoice> {
    match provider {
        Provider::Claude | Provider::DeepSeek => claude_efforts(),
        // the levels the agent has for its current model; only "Default" when it has none
        Provider::Copilot | Provider::Kimi | Provider::Antigravity => {
            let listed = crate::acp::listed_efforts(provider);
            claude_efforts().into_iter().filter(|e| e.id.as_ref().is_none_or(|id| listed.contains(id))).collect()
        }
        Provider::Codex => {
            claude_efforts().into_iter().filter(|e| e.id.as_deref().is_none_or(|id| crate::codex::effort_arg(Some(id)).is_some())).collect()
        }
    }
}

/// True when `ANTHROPIC_API_KEY` is set (and not empty) in the app's environment: what
/// [`ClaudeConnection::ApiKeyEnv`] needs.
pub fn api_key_in_env() -> bool {
    std::env::var_os("ANTHROPIC_API_KEY").is_some_and(|key| !key.is_empty())
}

/// Something sent along with a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attachment {
    /// A file Claude should look at. It is not inlined: its absolute path is appended to the
    /// prompt under an "Attached files:" line and Claude reads it with its own tools.
    File(PathBuf),
    /// An image, sent inside the message as base64. `media_type` is one of `image/png`,
    /// `image/jpeg`, `image/gif`, `image/webp`; `data` is the file's bytes, at most 5 MB;
    /// `name` is only used in error messages.
    Image { media_type: String, data: Arc<[u8]>, name: String },
}

/// One entry of the model picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    /// The value for [`ClaudeOptions::model`] / [`ClaudeSession::set_model`]; `None` is "Default".
    pub id: Option<String>,
    /// What to show.
    pub label: String,
}

/// A family of Claude models (Opus, Sonnet, …) with the versions offered under it. The picker
/// shows the family as a heading and its `models` as the rows beneath it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFamily {
    /// The family's name, shown as the heading ("Opus").
    pub label: String,
    /// Its current versions. Each [`ModelChoice`]'s `label` is the version alone ("4.8") and its
    /// `id` the full model name passed to `--model`.
    pub models: Vec<ModelChoice>,
    /// Its older versions, which the picker keeps in a menu of their own.
    pub older: Vec<ModelChoice>,
}

/// The oldest Claude Code that can run a model. A CLI older than that refuses it halfway
/// through the turn with "Claude Code 2.1.159 does not support this model; version 2.1.280 or
/// newer is required", which reaches the user as a red API error long after they picked it.
/// The picker uses this to grey the model out up front instead, saying what to update to.
///
/// Hand-maintained, and on purpose incomplete: a model is listed
/// only once a CLI was actually seen asking for a version, never on a guess. An unlisted model
/// is offered, and if the CLI then refuses it, [`note_cli_refused`] remembers that for the rest
/// of this run so the same wall is not walked into twice.
fn listed_min_cli(model: &str) -> Option<&'static str> {
    match model {
        // seen on 2026-12-21: Claude Code 2.1.159 refused it, asking for this
        "claude-opus-5-5" => Some("2.1.280"),
        _ => None,
    }
}

/// What the CLI itself asked for this run, per model. Filled by [`note_cli_refused`] and never
/// saved: a CLI that was updated must not stay greyed out until the app is restarted twice.
static REFUSED: Mutex<Option<BTreeMap<String, String>>> = Mutex::new(None);

/// The oldest Claude Code that can run `model`: what is listed for it, or the higher version the
/// CLI asked for this run. `None` when nothing is known, which means "offer it".
pub fn min_cli_version(model: &str) -> Option<String> {
    let listed = listed_min_cli(model).map(String::from);
    let refused = REFUSED.lock().ok().and_then(|map| map.as_ref()?.get(model).cloned());
    match (listed, refused) {
        (Some(listed), Some(refused)) => Some(if crate::update::is_newer(&refused, &listed) { refused } else { listed }),
        (listed, refused) => listed.or(refused),
    }
}

/// The version a "does not support this model" complaint asks for, when `error` is one.
pub fn cli_version_required(error: &str) -> Option<String> {
    if !error.contains("does not support this model") {
        return None;
    }
    error.split("version ").skip(1).find_map(|rest| {
        let (word, tail) = rest.split_once(' ')?;
        let word = word.trim_end_matches(',');
        (tail.starts_with("or newer") && crate::update::parse_version(word).is_some()).then(|| word.to_string())
    })
}

/// Remembers that the CLI refused `model` in `error`, so [`min_cli_version`] knows about it from
/// now on. Returns the version it asked for; `None` when `error` was about something else.
pub fn note_cli_refused(model: &str, error: &str) -> Option<String> {
    let needed = cli_version_required(error)?;
    if let Ok(mut map) = REFUSED.lock() {
        map.get_or_insert_with(BTreeMap::new).insert(model.to_string(), needed.clone());
    }
    Some(needed)
}

/// The Claude Code `model` needs when the copy on this computer (`installed`, as
/// [`crate::cli::InstalledCli::version`] has it) is too old for it; `None` when it can run the
/// model, when no requirement is known, or when the CLI did not say its version.
pub fn cli_too_old_for(model: &str, installed: Option<&str>) -> Option<String> {
    let needed = min_cli_version(model)?;
    crate::update::is_newer(&needed, installed?).then_some(needed)
}

/// The models offered for `provider`'s sessions: "Default" first. For Codex these are the
/// models the CLI lists for the signed-in account, read from its model cache (a small file;
/// only "Default" when it can not be read).
pub fn models_for(provider: Provider) -> Vec<ModelChoice> {
    match provider {
        Provider::Claude => crate::claude_models::claude_models(),
        Provider::Codex => std::iter::once(ModelChoice { id: None, label: "Default".to_string() })
            .chain(crate::codex::listed_models().into_iter().map(|(id, label)| ModelChoice { id: Some(id), label }))
            .collect(),
        Provider::DeepSeek => crate::deepseek::models(),
        Provider::Copilot | Provider::Kimi | Provider::Antigravity => {
            std::iter::once(ModelChoice { id: None, label: "Default".to_string() }).chain(crate::acp::listed_models(provider)).collect()
        }
    }
}

/// *blocking*. Has the agents that can say so list their models ([`models_for`]), unless they did
/// a few minutes ago; `again` asks in any case. Calls no model.
pub fn refresh_models(options: &ClaudeOptions, again: bool) {
    std::thread::scope(|scope| {
        scope.spawn(|| crate::acp::refresh_models(again));
        crate::claude_models::refresh(options, again);
    });
}

/// A model name as given by the UI: trimmed, and `None` when empty.
pub(crate) fn clean_model(model: Option<&str>) -> Option<String> {
    model.map(str::trim).filter(|m| !m.is_empty()).map(String::from)
}

/// A conversation with Claude Code or Codex. For Claude a CLI process runs for the whole
/// conversation; for Codex one runs per turn. Dropping it stops what runs. For several
/// conversations in a ticket, keep one `ClaudeSession` per conversation.
///
/// `on_event` is called on a background thread, one call at a time and in order. To reach the UI,
/// send the event over a channel and read it in a task spawned with `cx.spawn` (see
/// docs/GPUI_NOTES.md).
pub struct ClaudeSession {
    inner: SessionInner,
}

enum SessionInner {
    Claude(crate::claude::Session),
    Codex(crate::codex::Session),
    Acp(crate::acp::Session),
}

/// Calls the same method on whichever session runs.
macro_rules! each {
    ($self:ident, $session:ident => $call:expr) => {
        match &$self.inner {
            SessionInner::Claude($session) => $call,
            SessionInner::Codex($session) => $call,
            SessionInner::Acp($session) => $call,
        }
    };
}

impl ClaudeSession {
    /// Starts the CLI in `cwd` (the ticket folder, [`Ticket::dir`]) with the given options.
    /// Errors when the CLI is not installed or the folder is gone. No prompt is sent yet.
    ///
    /// With `options.resume`, `SessionStarted` is emitted at once (before this returns). For a
    /// new conversation it arrives when the CLI reports its id, possibly only after the first
    /// [`ClaudeSession::send`].
    pub fn start(
        cwd: &Path,
        options: &ClaudeOptions,
        on_event: impl Fn(ClaudeEvent) + Send + Sync + 'static,
    ) -> Result<ClaudeSession, String> {
        let inner = match options.provider {
            Provider::Claude | Provider::DeepSeek => SessionInner::Claude(crate::claude::Session::start(cwd, options, on_event)?),
            Provider::Codex => SessionInner::Codex(crate::codex::Session::start(cwd, options, on_event)?),
            Provider::Copilot | Provider::Kimi | Provider::Antigravity => SessionInner::Acp(crate::acp::Session::start(cwd, options, on_event)?),
        };
        Ok(ClaudeSession { inner })
    }

    /// Sends a user prompt with its attachments. Returns at once; the answer arrives through
    /// `on_event`, ending with `Done` (after an `Error` when the turn failed).
    ///
    /// `Err`: nothing was sent. An attachment was refused (image over 5 MB, unsupported image
    /// type), there is neither text nor attachment, or the process has exited (start a new
    /// session with `resume`). A prompt sent while a turn runs is queued by the CLI.
    pub fn send(&self, prompt: &str, attachments: &[Attachment]) -> Result<(), String> {
        each!(self, session => session.send(prompt, attachments))
    }

    /// Interrupts the current turn (a `Done { ok: false, .. }` follows, within about 5 seconds)
    /// or does nothing when idle. Returns at once.
    pub fn stop(&self) {
        each!(self, session => session.stop())
    }

    /// Chooses the model for the following turns; `None` is the CLI's default. Returns at once.
    /// The switch happens on the next [`ClaudeSession::send`] made while no turn runs: the CLI is
    /// restarted with `--resume` and the new `--model`, so the conversation continues. The session
    /// id stays the same.
    pub fn set_model(&self, model: Option<String>) {
        each!(self, session => session.set_model(model))
    }

    /// The model chosen with `start` or `set_model`; `None` is the CLI's default.
    pub fn model(&self) -> Option<String> {
        each!(self, session => session.model())
    }

    /// Chooses the effort for the following turns; `None` is the CLI's default. Returns at once.
    /// Like [`ClaudeSession::set_model`], the CLI restarts with `--resume` and the new `--effort`
    /// on the next send made while no turn runs.
    pub fn set_effort(&self, effort: Option<String>) {
        each!(self, session => session.set_effort(effort))
    }

    /// The effort chosen with `start` or `set_effort`; `None` is the CLI's default.
    pub fn effort(&self) -> Option<String> {
        each!(self, session => session.effort())
    }

    /// Chooses the permission mode (one of [`claude_permission_modes`]) for the following turns.
    /// Returns at once. Like [`ClaudeSession::set_model`], the CLI restarts with `--resume` and
    /// the new `--permission-mode` on the next send made while no turn runs.
    pub fn set_permission_mode(&self, mode: Option<String>) {
        each!(self, session => session.set_permission_mode(mode))
    }

    /// The permission mode the following turns run with.
    pub fn permission_mode(&self) -> String {
        each!(self, session => session.permission_mode())
    }

    /// Answers a [`ClaudeEvent::PermissionRequest`]: `allow` lets the call run, with `input` sent
    /// back unchanged; otherwise Claude is told the user did not allow it. Returns at once; does
    /// nothing if the process has since exited or restarted (the request is then never answered).
    /// A no-op for Codex, which never sends a `PermissionRequest`.
    pub fn respond_permission(&self, request_id: &str, allow: bool, input: &Value) {
        each!(self, session => session.respond_permission(request_id, allow, input))
    }

    /// Allows the call, and what `rules` say for the rest of the session. Only Claude Code offers them.
    pub fn always_allow(&self, request_id: &str, input: &Value, rules: &[String]) {
        match &self.inner {
            SessionInner::Claude(session) => session.always_allow(request_id, input, rules),
            _ => self.respond_permission(request_id, true, input),
        }
    }

    /// Answers a [`ClaudeEvent::Questions`]: `Some(answers)` gives Claude one answer per
    /// question, keyed by the question's text (several picks joined with ", ", or the user's own
    /// words); `None` tells it the user did not answer. Returns at once; like
    /// [`respond_permission`](Self::respond_permission) it does nothing if the process is gone.
    /// A no-op for Codex, which never asks.
    pub fn answer_questions(&self, request_id: &str, input: &Value, answers: Option<&[(String, String)]>) {
        each!(self, session => session.answer_questions(request_id, input, answers))
    }

    /// True when the CLI process has exited by itself (it crashed, or quit): `send` would fail
    /// and no `Done` will come. Start a new session with `resume`. Always false for Codex, which
    /// runs a process per turn and ends every turn with `Done`. Returns at once. Already
    /// correct while the `Error` event that reports the exit is handled.
    pub fn has_exited(&self) -> bool {
        each!(self, session => session.has_exited())
    }

    /// Which CLI this conversation runs on.
    pub fn provider(&self) -> Provider {
        match &self.inner {
            SessionInner::Claude(session) => session.provider(),
            SessionInner::Codex(_) => Provider::Codex,
            SessionInner::Acp(session) => session.provider(),
        }
    }

    /// The session id, for [`ClaudeOptions::resume`] next time. `None` until it is known: for a
    /// new conversation it arrives asynchronously (see [`ClaudeEvent::SessionStarted`]).
    pub fn session_id(&self) -> Option<String> {
        each!(self, session => session.session_id())
    }
}

/// A conversation found in Claude Code's or Codex's own history, see [`list_past_sessions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PastSession {
    /// Whose history it is in; resume it with that provider.
    pub provider: Provider,
    /// The session id, for [`ClaudeOptions::resume`].
    pub id: String,
    /// The first prompt of the conversation, on one line, at most 60 characters.
    pub title: String,
    /// The same, cut much later: for where there is room to read it.
    pub full_title: String,
    /// The latest prompt, cut like `title`: what the conversation came to be about. `None` when
    /// it is the first one, or is not found near the end of the transcript.
    pub last_prompt: Option<String>,
    /// The first and the latest prompt in lower case and less cut, to search in.
    pub search_text: String,
    /// When the transcript was last written, in seconds since 1970 (UTC).
    pub modified_unix: u64,
}

/// One step of a stored conversation, see [`load_past_transcript`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptItem {
    /// A prompt the user sent.
    User(String),
    /// A text block of Claude's answer (Markdown).
    Assistant(String),
    /// A tool call, as in [`ClaudeEvent::ToolUse`]; `ok` false when its result was an error,
    /// `output` as in [`ClaudeEvent::ToolResult`].
    Tool { name: String, summary: String, ok: bool, detail: Option<String>, output: Option<String> },
}
