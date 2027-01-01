//! A Claude Code CLI session: spawn the CLI, parse its stream-json output into
//! [`ClaudeEvent`]s, send prompts, stop a turn.
//!
//! The CLI runs as one long-lived process per session:
//!
//! ```text
//! claude -p --output-format stream-json --input-format stream-json --verbose
//!        --include-partial-messages --permission-mode <mode> --permission-prompt-tool stdio
//!        [--model <name>] [--effort <level>] [--resume <session_id>] [--add-dir <dir>]...
//! ```
//!
//! with cwd = the ticket folder. Each prompt is one JSON line on stdin, each event one JSON line
//! on stdout.
//!
//! # What this was checked against (2026-12-17)
//!
//! - <https://code.claude.com/docs/en/headless> ("Run Claude Code programmatically"): read in
//!   full. Confirms `--output-format stream-json` + `--verbose` + `--include-partial-messages`,
//!   the `stream_event` / `text_delta` shape (`.event.delta.type == "text_delta"`,
//!   `.event.delta.text`), the `system`/`init` event and its `capabilities` list, `system`/
//!   `api_retry`, `parent_tool_use_id` on subagent messages, `--resume <session_id>`,
//!   `--permission-mode acceptEdits`, the SIGTERM behaviour (exit code 143, the turn is left
//!   unfinished, Bash process trees are terminated) and that a turn can be ended with SIGINT or
//!   the SDK's `interrupt()`.
//! - <https://code.claude.com/docs/en/agent-sdk/typescript>: only partly readable (the fetch tool
//!   cut the page off). Read: `Query.interrupt()`, `SDKControlInterruptResponse`, the
//!   `interrupt_receipt_v1` / `interrupt_cancel_queued_v1` capabilities, and that a client driving
//!   the control protocol directly may set `cancel_queued: true` on the `interrupt` control
//!   request. The sections with the message types (`SDKAssistantMessage`, `SDKUserMessage`,
//!   `SDKResultMessage`, `SDKSystemMessage`) were past the cut and were NOT read.
//! - `claude --help` of the CLI, version 2.1.351: every flag used here
//!   exists with the spelling used here. `--permission-mode` choices are `acceptEdits`, `auto`,
//!   `bypassPermissions`, `manual`, `dontAsk`, `plan`. `--add-dir` takes `<directories...>`
//!   (variadic), so it is passed last. No prompt was sent; nothing here was run against a real,
//!   logged-in CLI.
//! - NOT read (the fetch was refused): <https://code.claude.com/docs/en/cli-reference> and
//!   <https://code.claude.com/docs/en/agent-sdk/streaming-output>.
//!
//! # Not confirmed by an official page
//!
//! - The stdin line for a prompt, `{"type":"user","message":{"role":"user","content":[...]}}`.
//!   The headless page names `--input-format stream-json` but shows no example line.
//! - The exact JSON of `assistant`, `user` (tool_result) and `result` lines (`message.content[]`
//!   blocks, `is_error`, `total_cost_usd`, `subtype`, `errors`). The headless page only says that
//!   a result holds "the running cost total" and that `--output-format json` has
//!   `total_cost_usd` and `session_id`. The shapes parsed here are the long-standing ones.
//! - The wire shape of the interrupt control request,
//!   `{"type":"control_request","request_id":"...","request":{"subtype":"interrupt"}}`. The SDK
//!   page says the request exists and has a `cancel_queued` field; the envelope comes from
//!   third-party clients of the same protocol. Where `cancel_queued` sits (inside `request`) is
//!   an assumption.
//! - What follows an interrupt on stdout (the docs say the turn's result message follows the
//!   interrupt receipt "on a clean interrupt", not what its `subtype` / `is_error` are).
//! - The name of the field of `system`/`init` that holds the model. Read again on 2026-12-17:
//!   the headless page ("Read session metadata") says "The `system/init` event reports session
//!   metadata including the model, tools, MCP servers, and loaded plugins" and names the fields
//!   `plugins`, `plugin_errors`, `mcp_servers`, `mcp_server_errors` and `capabilities`, but not
//!   the model's. `model` (a string with the full model id) is the long-standing name and what
//!   is parsed here; the `SDKSystemMessage` type on the TypeScript SDK page could not be read
//!   (the page is cut off before it) and the CLI binary is compiled, so
//!   its init object could not be read either. If the field is absent or not a string,
//!   `SessionStarted` carries `model: None`; the picker then falls back to the session's chosen
//!   model (Claude always has one) rather than naming the resolved id.
//! - When `system`/`init` is printed with stream-json input: at process start, or only once the
//!   first prompt arrives. If it is the latter, `SessionStarted` for a new conversation arrives
//!   after the first [`Session::send`], not right after [`Session::start`].
//! - Whether an error result (for example "not logged in") is also printed as assistant text.
//!   If it is, the UI shows it twice: once as `Text`, once as `Error`.
//!
//! Because of this, the parser is lenient: anything it does not recognise gives no events.
//!
//! # Streamed text and the final text
//!
//! With `--include-partial-messages` the CLI prints `text_delta` events while a text block
//! streams, then the complete `assistant` message. Both are passed on: [`ClaudeEvent::TextDelta`]
//! for each delta, then [`ClaudeEvent::Text`] with the whole block. The rule for the UI: keep one
//! "streaming" buffer; append every `TextDelta` to it; on `Text`, replace the buffer with that
//! text and close it (the next `TextDelta` starts a new one). `ToolUse` and `Done` also close it.
//!
//! Text of subagents (lines with a non-null `parent_tool_use_id`) is dropped; their tool calls
//! and tool results are passed on like those of the main conversation.
//!
//! # Stopping
//!
//! [`Session::stop`] writes an `interrupt` control request to stdin (with `cancel_queued: true`,
//! so prompts sent while the turn ran do not start once it stops; CLIs before v2.1.219 ignore the
//! field). The CLI ends the turn and prints its result, which reaches the UI as
//! `Done { ok: false, .. }`. If no result arrives within [`INTERRUPT_GRACE`], the process is
//! stopped (SIGTERM, then kill) and `Done { ok: false, cost_usd: None }` is emitted; the next
//! [`Session::send`] starts a new process with `--resume <last session id>`. SIGINT is the other
//! documented way to end a turn; it is not used because it needs a libc call.
//!
//! # Slash commands
//!
//! A prompt that starts with `/name` runs that skill or command, also on stream-json input.
//! Checked on 2026-12-20 with a real, logged-in CLI (v2.1.332): a project skill
//! (`.claude/skills/<name>/SKILL.md`) sent as the text `/<name>` was run, and the built-in
//! commands that were tried (`/context`, `/usage`, `/compact`, `/config`, `/model`, `/mcp`,
//! `/clear`) answered at once, without a model call. The `init` line lists the names in
//! `slash_commands` (skills, custom commands, those of plugins as `plugin:name`, built-ins),
//! the skills among them again in `skills`, and in `terminal_slash_commands` the ones that need
//! a terminal (`doctor`, `color`, `focus`, `reload-plugins`). It has no descriptions.
//! [`ClaudeEvent::Commands`] passes the first list on without the last.
//!
//! The descriptions, and the whole list before any prompt was sent, come from the `initialize`
//! control request of the SDKs, which [`read_catalog`] sends to a process of its own. Checked on
//! 2026-12-22 (v2.1.355): the answer comes in about 0.1 s without a model call, and the CLI exits
//! when stdin closes after it. `response.response` holds `commands` (`name`, `description`,
//! `argumentHint`, and for some `aliases` and a shorter `menuDescription`) and `agents` (`name`,
//! `description`). Its commands were those of `init`, the terminal-only ones included. It also
//! holds `models`, which [`crate::claude_models`] describes.
//!
//! # Model
//!
//! `--model <name>` is passed when a model is chosen; without it the CLI uses the user's default.
//! `claude --help` (v2.1.351) describes the value as "an alias for the latest model (e.g. 'fable',
//! 'opus', or 'sonnet') or a model's full name". The model of a running process is not changed in
//! place: [`Session::set_model`] only records the choice, and the next [`Session::send`] made
//! while no turn runs stops the process and starts a new one with `--resume <last session id>`
//! and the new `--model`. The help text of `--fork-session` ("create a new session ID instead of
//! reusing the original") implies a plain `--resume` keeps the session id. Not run against a
//! real CLI.
//!
//! [`Session::set_effort`] and [`Session::set_permission_mode`] work the same way: the choice is
//! recorded, and the next send made while no turn runs restarts the CLI with `--resume` and the
//! new `--effort` / `--permission-mode`.
//!
//! # Effort
//!
//! `claude --help` (v2.1.332, run on 2026-12-17) lists `--effort <level>` with the levels `low`,
//! `medium`, `high`, `xhigh`, `max` ([`EFFORTS`]). An unknown level does not fail the CLI: it
//! prints "Warning: Unknown --effort value 'bogus' — ignoring it and using the default effort"
//! and goes on. Still, only the listed levels are passed ([`effort_arg`]). Without `--effort`
//! the CLI uses the user's own default.
//!
//! # Attachments
//!
//! [`user_message_line`] builds the stdin line. Images are sent as `image` content blocks in the
//! Messages API shape (`{"type":"image","source":{"type":"base64","media_type":..,"data":..}}`),
//! before the text block. That the CLI accepts image blocks on stream-json input is NOT
//! confirmed by a page that was read or by a run. Files are not inlined: their absolute paths
//! are appended to the prompt under an "Attached files:" line, and Claude reads them with its
//! Read tool. The `@path` mention form of the interactive prompt is not used, because nothing
//! that was read says it is expanded for stream-json input in `-p` mode.
//!
//! # Permissions
//!
//! `--permission-mode` is always passed, one of [`PERMISSION_MODES`]; [`DEFAULT_PERMISSION_MODE`]
//! when none or an unknown one is given. Checked with a real CLI (v2.1.332, 2026-12-17, tiny
//! prompts in an empty temp folder): `--permission-mode bypassPermissions` alone is enough in
//! `-p` mode, no `--dangerously-skip-permissions` or `--allow-dangerously-skip-permissions` is
//! needed. The `init` line then reports `"permissionMode":"bypassPermissions"`, and a Bash call
//! that `acceptEdits` denied (a `python3 -c` that writes a file; listed in `permission_denials`)
//! ran and wrote the file. `auto` is accepted as well (`init` reports `"auto"`). Without the flag
//! `init` reports `"default"`.
//!
//! With `acceptEdits` (the default): file edits and common filesystem commands (`mkdir`,
//! `touch`, `mv`, `cp`) run without asking; reads in the working directories and read-only
//! commands need no approval in any mode. Per the headless page, in a `-p` run a call that still
//! needs approval (most other shell commands, network requests) "is denied unless something
//! approves it", such as a `PermissionRequest` hook, a `--permission-prompt-tool`, or an
//! `--allowedTools` / `permissions.allow` rule in the user's settings. Nothing blocks: Claude is
//! told the call was denied and carries on.
//!
//! This app passes `--permission-prompt-tool stdio`, so a call that is not pre-approved and not
//! outright denied arrives instead as a `can_use_tool` control request on stdout (interleaved
//! with the regular stream-json lines, same envelope as the `interrupt` request this app already
//! sends, see [`interrupt_line`]):
//! `{"type":"control_request","request_id":"...","request":{"subtype":"can_use_tool",
//! "tool_name":"Bash","input":{"command":"..."},"tool_use_id":"...", ..}}`.
//! [`parse_control_request`] turns this into [`ClaudeEvent::PermissionRequest`];
//! [`Session::respond_permission`] answers it with a `control_response` line:
//! `{"type":"control_response","response":{"subtype":"success","request_id":"...",
//! "response":{"behavior":"allow","updatedInput":...}}}` (or `"behavior":"deny","message":"..."`).
//! `updatedInput` is the original `input` sent back unchanged (this app does not let the user
//! edit a call before allowing it).
//!
//! # Questions
//!
//! Without `--permission-prompt-tool stdio` the CLI does not offer Claude the `AskUserQuestion`
//! tool at all (`ToolSearch` finds "No matching deferred tools"). With it, a question is a
//! `can_use_tool` request too, in every permission mode (`bypassPermissions` included), with
//! `"requires_user_interaction":true` and `input`
//! `{"questions":[{"question","header","options":[{"label","description"}],"multiSelect"}]}`.
//! [`parse_control_request`] reports it as [`ClaudeEvent::Questions`];
//! [`Session::answer_questions`] allows the call with `updatedInput` = the input plus
//! `"answers":{"<question text>":"<answer>"}`: a pick's label, several labels joined with ", ",
//! or the user's own words. Claude then gets the tool result `The user answered: "<question>"=
//! "<answer>", ...`. A deny tells Claude the user did not answer.
//!
//! All of this (a Bash prompt allowed, a question answered with a free-text and a multi-select
//! answer, in `acceptEdits` and `bypassPermissions`) was checked against CLI 2.1.332 on
//! 2026-12-18. When stdin closes with a request unanswered, the CLI rejects the call.
//!
//! A call still denied outright (nothing answers it in time, or a rule denies it with no prompt)
//! still arrives as `ToolUse` followed by `ToolResult { ok: false, .. }`, with the tool named in
//! the final result's `permission_denials` ([`denied_tools`]), and Claude usually says in its
//! answer that it was not allowed.

pub mod task_output;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use wait_timeout::ChildExt;

use base64::Engine;

use crate::agent::{clean_model, AgentOutcome, Attachment, ClaudeEvent, ClaudeOptions, Provider, Question, QuestionOption, RateWindow};
use crate::skills::{is_command_name, AgentEntry, Catalog, SlashCommand};
use crate::proc::{collect_stderr, join_within, lock, terminate_owned, TERM_GRACE};
use crate::rules::Rules;
use crate::state::{ClaudeConnection, McpServerConfig};
use crate::text::{capped, one_line, str_field};

/// The error when the `claude` program is not on the PATH.
pub const NOT_FOUND: &str = "Claude Code CLI not found; install it and run `claude` once to log in";

/// How long [`Session::stop`] waits for the CLI to end the turn before the process is killed.
pub const INTERRUPT_GRACE: Duration = Duration::from_secs(5);

/// Largest image that can be attached, in bytes (before base64).
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Image types the Messages API accepts.
pub const IMAGE_MEDIA_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Longest tool summary, in characters: 80 and the "…" of a cut.
const SUMMARY_CHARS: usize = 81;

/// Longest input or output of a call kept for the user to read, in characters: enough for a stack
/// trace or a compiler's errors without letting a command that dumps megabytes bloat the
/// conversation.
pub(crate) const OUTPUT_CHARS: usize = 20_000;

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

/// Turns one line of the CLI's stream-json output into events. Unknown or malformed lines give
/// no events; this never panics.
pub fn parse_line(line: &str) -> Vec<ClaudeEvent> {
    let line = line.trim();
    if line.is_empty() {
        return Vec::new();
    }
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return Vec::new();
    };
    // Lines of a subagent carry the id of the tool call that started it.
    let from_subagent = value.get("parent_tool_use_id").is_some_and(|id| !id.is_null());

    match kind {
        "system" => parse_system(&value),
        "stream_event" => parse_stream_event(&value, from_subagent),
        "assistant" => parse_assistant(&value, parent_tool_use_id(&value)),
        "user" => parse_user(&value),
        "result" => parse_result(&value),
        "rate_limit_event" => parse_rate_limits(&value),
        "control_request" => parse_control_request(&value),
        "error" => vec![ClaudeEvent::Error(error_message(&value))],
        _ => Vec::new(),
    }
}

/// A `can_use_tool` control request (see the module docs' "Permissions" section) into
/// [`ClaudeEvent::PermissionRequest`]. Any other `control_request` subtype (this app currently
/// sends `interrupt` requests but does not expect to receive any) gives nothing.
fn parse_control_request(value: &Value) -> Vec<ClaudeEvent> {
    let Some(request) = value.get("request") else {
        return Vec::new();
    };
    if str_field(request, "subtype") != Some("can_use_tool") {
        return Vec::new();
    }
    let Some(request_id) = str_field(value, "request_id").map(String::from) else {
        return Vec::new();
    };
    let tool_use_id = str_field(request, "tool_use_id").map(String::from);
    let tool_name = str_field(request, "tool_name").unwrap_or_default().to_string();
    let input = request.get("input").cloned().unwrap_or(Value::Null);
    if tool_name == "AskUserQuestion" {
        let questions = parse_questions(&input);
        if !questions.is_empty() {
            return vec![ClaudeEvent::Questions { request_id, tool_use_id, questions, input }];
        }
    }
    let summary = tool_summary(&tool_name, &input);
    let always = crate::rules::offered(request.get("permission_suggestions").unwrap_or(&Value::Null));
    vec![ClaudeEvent::PermissionRequest { request_id, tool_use_id, tool_name, summary, input, always }]
}

/// The questions of an `AskUserQuestion` input (see the module docs' "Questions" section).
/// Questions without text or options are left out.
fn parse_questions(input: &Value) -> Vec<Question> {
    let Some(questions) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    questions
        .iter()
        .filter_map(|question| {
            let text = str_field(question, "question").map(str::trim).filter(|t| !t.is_empty())?;
            let options: Vec<QuestionOption> = question
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|option| {
                    let label = str_field(option, "label").map(str::trim).filter(|l| !l.is_empty())?;
                    let description = str_field(option, "description").unwrap_or_default().trim();
                    Some(QuestionOption { label: label.to_string(), description: description.to_string() })
                })
                .collect();
            (!options.is_empty()).then(|| Question {
                question: text.to_string(),
                header: str_field(question, "header").unwrap_or_default().trim().to_string(),
                options,
                multi_select: question.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

fn parse_system(value: &Value) -> Vec<ClaudeEvent> {
    match str_field(value, "subtype") {
        Some("init") => {}
        Some("task_started" | "task_progress" | "task_notification") => return parse_task(value),
        Some("background_tasks_changed") => {
            return match value.get("tasks").and_then(Value::as_array) {
                Some(tasks) => vec![ClaudeEvent::BackgroundTasks(tasks.len())],
                None => Vec::new(),
            };
        }
        _ => return Vec::new(),
    }
    // init starts every turn
    let mut events = Vec::with_capacity(3);
    if let Some(id) = str_field(value, "session_id").filter(|id| !id.is_empty()) {
        // `model` is the full id of the model the session runs on (see the module docs).
        let model = str_field(value, "model").map(str::trim).filter(|m| !m.is_empty()).map(String::from);
        events.push(ClaudeEvent::SessionStarted { session_id: id.to_string(), model });
    }
    events.extend(init_commands(value).map(ClaudeEvent::Commands));
    events.push(ClaudeEvent::TurnBegan);
    events
}

/// The `slash_commands` of an `init` line without its `terminal_slash_commands`: what a prompt
/// may start with after a `/` (see "Slash commands" in the module docs). `None` when the line
/// has no such list.
fn init_commands(init: &Value) -> Option<Vec<String>> {
    let names = |field: &str| {
        init.get(field).and_then(Value::as_array).map(|list| list.iter().filter_map(Value::as_str).collect::<Vec<_>>())
    };
    let terminal_only = names("terminal_slash_commands").unwrap_or_default();
    let all = names("slash_commands")?;
    Some(all.into_iter().filter(|name| !name.is_empty() && !terminal_only.contains(name)).map(String::from).collect())
}

/// How long the CLI gets to say what it offers.
const CATALOG_TIMEOUT: Duration = Duration::from_secs(20);

/// *blocking*. Asks the CLI what a prompt in `cwd` can use: its commands and subagents, with
/// their descriptions (see "Slash commands" in the module docs). Runs a process of its own that
/// starts no hooks and no MCP servers, saves no session and calls no model.
pub fn read_catalog(cwd: &Path, options: &ClaudeOptions) -> Result<Catalog, String> {
    initialize(cwd, options, parse_catalog)
}

/// *blocking*. The `models` list of the same answer, as the CLI gives it
/// (see [`crate::claude_models`]).
pub(crate) fn read_models(cwd: &Path, options: &ClaudeOptions) -> Result<Value, String> {
    initialize(cwd, options, |line| Some(initialize_answer(line)?.get("models")?.clone()))
}

/// Sends `initialize` to a CLI started for it, and gives the first line `parse` makes something of.
fn initialize<T>(cwd: &Path, options: &ClaudeOptions, parse: impl Fn(&str) -> Option<T>) -> Result<T, String> {
    let program = match &options.program {
        Some(program) => program.clone(),
        None => crate::env::find("claude").ok_or_else(|| NOT_FOUND.to_string())?,
    };
    let mut command = crate::env::command(&program);
    command.current_dir(cwd).args(["-p", "--output-format", "stream-json", "--input-format", "stream-json", "--verbose"]);
    command.args(["--strict-mcp-config", "--no-session-persistence", "--settings", r#"{"disableAllHooks":true}"#]);
    for dir in &options.add_dirs {
        command.arg("--add-dir").arg(dir);
    }
    for name in env_to_remove(options.connection) {
        command.env_remove(name);
    }
    let request = json!({ "type": "control_request", "request_id": "catalog", "request": { "subtype": "initialize" } });
    let done = crate::proc::run(command, Some(format!("{request}\n").into_bytes()), CATALOG_TIMEOUT)
        .map_err(|e| format!("Could not start Claude ({}): {e}", program.display()))?;
    done.out().lines().find_map(parse).ok_or_else(|| format!("Claude did not say what it offers: {}", capped(&done.err(), 300).unwrap_or_default()))
}

/// The CLI's answer to `initialize`; `None` for any other line.
fn initialize_answer(line: &str) -> Option<Value> {
    let mut value: Value = serde_json::from_str(line).ok()?;
    if value.get("type")?.as_str()? != "control_response" {
        return None;
    }
    Some(value.get_mut("response")?.get_mut("response")?.take())
}

/// The [`Catalog`] in the CLI's answer to `initialize`; `None` for any other line.
fn parse_catalog(line: &str) -> Option<Catalog> {
    let answer = initialize_answer(line)?;
    let entries = |field: &str| answer.get(field).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let text = |entry: &Value, field: &str| {
        let text = entry.get(field).and_then(Value::as_str).unwrap_or_default();
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    answer.get("commands")?.as_array()?;
    let commands = entries("commands")
        .iter()
        .map(|entry| {
            let short = text(entry, "menuDescription");
            SlashCommand {
                name: text(entry, "name"),
                description: if short.is_empty() { text(entry, "description") } else { short },
                hint: text(entry, "argumentHint"),
                aliases: entry
                    .get("aliases")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_str).map(String::from).collect())
                    .unwrap_or_default(),
            }
        })
        .filter(|command| is_command_name(&command.name))
        .collect();
    let agents = entries("agents")
        .iter()
        .map(|entry| AgentEntry { name: text(entry, "name"), description: text(entry, "description") })
        .filter(|agent| is_command_name(&agent.name))
        .collect();
    Some(Catalog { commands, agents })
}

/// The CLI's task lines, as v2.1.332 prints them (checked on 2026-12-18 with a run that started
/// a foreground and a background subagent):
///
/// - `task_started`: `task_id`, `tool_use_id`, `description`, `subagent_type`,
///   `is_backgrounded`, `task_type` (`local_agent` for a subagent, `local_bash` for a shell,
///   also the shells a subagent runs, which carry `owned_by_subagent` and `parent_task_id`).
/// - `task_progress`: `task_id`, `description` ("Running Pause for 4 seconds"),
///   `usage` (`total_tokens`, `tool_uses`, `duration_ms`), `last_tool_name`.
/// - `task_notification`: `task_id`, `status` (`completed`, and per the SDK's types `failed` or
///   `stopped`), `summary` (what the subagent answered when `summary_is_report`), `output_file`,
///   `usage`. Shells get one too.
///
/// A background shell (checked on 2026-12-18): `task_started` with `task_type` `local_bash`,
/// `is_backgrounded` true and the `description` of its `Bash` call; its `task_notification` has
/// `status` `completed` and a summary such as `Background command "…" completed (exit code 0)`.
/// A long foreground command gets a task too (`is_backgrounded` false); its tool row shows it.
///
/// Subagents start an [`ClaudeEvent::AgentStarted`], background shells of the session (not of a
/// subagent) a [`ClaudeEvent::CommandStarted`]; progress and ends are passed on for any task,
/// and the panel ignores ids it never saw start. A task that says it completed but whose summary
/// names a non-zero exit code failed.
fn parse_task(value: &Value) -> Vec<ClaudeEvent> {
    let Some(task_id) = str_field(value, "task_id").filter(|id| !id.is_empty()).map(String::from) else {
        return Vec::new();
    };
    let event = match str_field(value, "subtype") {
        Some("task_started") => {
            let background = value.get("is_backgrounded").and_then(Value::as_bool).unwrap_or(false);
            let of_subagent = value.get("owned_by_subagent").and_then(Value::as_bool).unwrap_or(false);
            let tool_use_id = str_field(value, "tool_use_id").filter(|id| !id.is_empty()).map(String::from);
            if str_field(value, "task_type") == Some("local_bash") && background && !of_subagent {
                let description = one_line(str_field(value, "description").unwrap_or_default(), SUMMARY_CHARS);
                return vec![ClaudeEvent::CommandStarted { task_id, description, tool_use_id }];
            }
            if str_field(value, "task_type") != Some("local_agent") {
                return Vec::new();
            }
            let description = one_line(str_field(value, "description").unwrap_or_default(), SUMMARY_CHARS);
            let kind = str_field(value, "subagent_type").map(str::trim).filter(|k| !k.is_empty()).map(String::from);
            ClaudeEvent::AgentStarted { task_id, description, kind, background, tool_use_id }
        }
        Some("task_progress") => {
            let activity = str_field(value, "description")
                .map(|text| text.trim().strip_prefix("Running ").unwrap_or(text.trim()))
                .filter(|text| !text.is_empty())
                .map(|text| one_line(text, SUMMARY_CHARS));
            let usage = value.get("usage");
            let number = |key: &str| usage.and_then(|u| u.get(key)).and_then(Value::as_u64);
            ClaudeEvent::AgentProgress { task_id, activity, tool_uses: number("tool_uses"), tokens: number("total_tokens") }
        }
        Some("task_notification") => {
            let summary = str_field(value, "summary").unwrap_or_default();
            let exit_code = exit_code(summary);
            let outcome = match str_field(value, "status") {
                Some("failed") | Some("error") => AgentOutcome::Failed,
                Some("stopped") | Some("killed") | Some("cancelled") => AgentOutcome::Stopped,
                _ if exit_code.is_some_and(|code| code != 0) => AgentOutcome::Failed,
                _ => AgentOutcome::Completed,
            };
            // else it only repeats the description and the status
            let is_report = value.get("summary_is_report").and_then(Value::as_bool).unwrap_or(false);
            let report = is_report.then(|| capped(summary, OUTPUT_CHARS)).flatten();
            let output_file = str_field(value, "output_file").map(PathBuf::from).filter(|file| file.is_absolute());
            ClaudeEvent::AgentEnded { task_id, outcome, exit_code, report, output_file }
        }
        _ => return Vec::new(),
    };
    vec![event]
}

/// The exit code a task's summary names: `… completed (exit code 2)` gives 2.
fn exit_code(summary: &str) -> Option<i64> {
    let (_, after) = summary.rsplit_once("(exit code ")?;
    after.split(')').next()?.trim().parse().ok()
}

fn parse_stream_event(value: &Value, from_subagent: bool) -> Vec<ClaudeEvent> {
    let Some(event) = value.get("event") else {
        return Vec::new();
    };
    match str_field(event, "type") {
        Some("content_block_delta") if !from_subagent => {
            let Some(delta) = event.get("delta") else {
                return Vec::new();
            };
            match (str_field(delta, "type"), str_field(delta, "text")) {
                (Some("text_delta"), Some(text)) if !text.is_empty() => vec![ClaudeEvent::TextDelta(text.to_string())],
                _ => Vec::new(),
            }
        }
        Some("error") => vec![ClaudeEvent::Error(error_message(event))],
        _ => Vec::new(),
    }
}

/// The `parent_tool_use_id` of a line: the `Agent`/`Task` call whose subagent printed it.
fn parent_tool_use_id(value: &Value) -> Option<String> {
    str_field(value, "parent_tool_use_id").filter(|id| !id.is_empty()).map(String::from)
}

fn parse_assistant(value: &Value, parent: Option<String>) -> Vec<ClaudeEvent> {
    let from_subagent = parent.is_some();
    let mut events = Vec::new();
    for block in content_blocks(value) {
        match str_field(block, "type") {
            Some("text") if !from_subagent => {
                if let Some(text) = str_field(block, "text").filter(|t| !t.is_empty()) {
                    events.push(ClaudeEvent::Text(text.to_string()));
                }
            }
            Some("tool_use") => {
                let name = str_field(block, "name").unwrap_or_default().to_string();
                let input = block.get("input").unwrap_or(&Value::Null);
                let summary = tool_summary(&name, input);
                let lines = tool_line_counts(&name, input);
                let detail = tool_detail(&name, input);
                let id = str_field(block, "id").filter(|id| !id.is_empty()).map(String::from);
                // its own task list (a subagent's is not shown)
                let todo = if from_subagent { None } else { crate::todos::claude_tool_use(&name, id.as_deref(), input) };
                events.push(ClaudeEvent::ToolUse { name, summary, id, parent: parent.clone(), lines, detail });
                events.extend(todo.map(ClaudeEvent::Todo));
            }
            _ => {}
        }
    }
    if let Some((input, output)) = message_usage(value.get("message").and_then(|m| m.get("usage"))) {
        let message_id = value.get("message").and_then(|m| str_field(m, "id")).filter(|id| !id.is_empty()).map(String::from);
        events.push(ClaudeEvent::Usage { message_id, input, output });
    }
    if !from_subagent {
        if let Some(tokens) = context_tokens(value.get("message").and_then(|m| m.get("usage"))) {
            let model = value.get("message").and_then(|m| str_field(m, "model")).map(str::trim).filter(|m| !m.is_empty());
            events.push(ClaudeEvent::ContextUsed { model: model.map(String::from), tokens });
        }
    }
    events
}

/// The tokens a message's `usage` puts in the context: its input (new, written to the cache,
/// read from the cache) plus its output. `None` when there is no usage or it adds up to 0.
fn context_tokens(usage: Option<&Value>) -> Option<u64> {
    let usage = usage?;
    let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let total = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"]
        .into_iter()
        .map(field)
        .fold(0u64, u64::saturating_add);
    (total > 0).then_some(total)
}

/// A message's `usage` as (input, output): the input counts new tokens, those written to the
/// cache and those read from it. `None` when there is no usage or it adds up to 0.
fn message_usage(usage: Option<&Value>) -> Option<(u64, u64)> {
    let usage = usage?;
    let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let input = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"]
        .into_iter()
        .map(field)
        .fold(0u64, u64::saturating_add);
    let output = field("output_tokens");
    (input > 0 || output > 0).then_some((input, output))
}

/// The windows of a `rate_limit_event`. Checked against the CLI (v2.1.332, 2026-12-17):
/// `rate_limit_info` holds `unifiedWindows` (`five_hour`, `seven_day`, each with `utilization`
/// 0..1, `resetsAt` in Unix seconds, `status`), and also the window it is about at the top level
/// (`rateLimitType`, `utilization`, `resetsAt`, `status`). The top-level one is used only when
/// `unifiedWindows` is missing. A line without any window (`{"status":"allowed"}`) gives nothing.
fn parse_rate_limits(value: &Value) -> Vec<ClaudeEvent> {
    let Some(info) = value.get("rate_limit_info") else {
        return Vec::new();
    };
    let window = |kind: &str, fields: &Value| RateWindow {
        kind: kind.to_string(),
        utilization: fields.get("utilization").and_then(Value::as_f64).filter(|u| u.is_finite()).map(|u| u.clamp(0., 1.)),
        resets_at: fields.get("resetsAt").and_then(Value::as_u64),
        status: str_field(fields, "status").map(String::from),
    };
    let mut windows: Vec<RateWindow> = match info.get("unifiedWindows").and_then(Value::as_object) {
        Some(map) => map.iter().filter(|(_, fields)| fields.is_object()).map(|(kind, fields)| window(kind, fields)).collect(),
        None => str_field(info, "rateLimitType").map(|kind| vec![window(kind, info)]).unwrap_or_default(),
    };
    // a window that says nothing is no window
    windows.retain(|w| w.utilization.is_some() || w.resets_at.is_some());
    // shortest first: five hours, then the week, then whatever else
    let rank = |kind: &str| match kind {
        "five_hour" => 0,
        "seven_day" => 1,
        _ => 2,
    };
    windows.sort_by(|a, b| rank(&a.kind).cmp(&rank(&b.kind)).then_with(|| a.kind.cmp(&b.kind)));
    if windows.is_empty() {
        return Vec::new();
    }
    vec![ClaudeEvent::RateLimits(windows)]
}

fn parse_user(value: &Value) -> Vec<ClaudeEvent> {
    let from_subagent = parent_tool_use_id(value).is_some();
    content_blocks(value)
        .iter()
        .filter(|block| str_field(block, "type") == Some("tool_result"))
        .flat_map(|block| {
            let is_error = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let text = tool_result_text(block);
            let server_url = crate::dev_server::announced_url(&text);
            let reason = is_error.then(|| one_line(&text, SUMMARY_CHARS)).filter(|r| !r.is_empty());
            // the full result, kept over its lines, so the user can open the row and read it
            let output = capped(&text, OUTPUT_CHARS);
            let id = str_field(block, "tool_use_id").filter(|id| !id.is_empty()).map(String::from);
            // web pages the command opened through Tandom's `open`
            let opened = crate::browser_shim::opened_urls(&text).into_iter().map(ClaudeEvent::OpenUrl);
            // a task of its own list got its id (a subagent's list is not shown)
            let todo = (!is_error && !from_subagent)
                .then(|| crate::todos::claude_tool_result(value, id.as_deref().unwrap_or_default(), &text))
                .flatten()
                .map(ClaudeEvent::Todo);
            std::iter::once(ClaudeEvent::ToolResult { ok: !is_error, server_url, reason, output, id }).chain(opened).chain(todo)
        })
        .collect()
}

/// The text of a `tool_result` block: its `content` string, or its `text` blocks joined.
pub(crate) fn tool_result_text(block: &Value) -> String {
    match block.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            parts.iter().filter_map(|part| str_field(part, "text")).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

fn parse_result(value: &Value) -> Vec<ClaudeEvent> {
    let subtype = str_field(value, "subtype");
    let is_error = value
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| subtype.is_some_and(|s| s != "success"));
    let cost_usd = value.get("total_cost_usd").and_then(Value::as_f64);

    let mut events = Vec::new();
    if is_error {
        // Done has no room for the reason, so it goes ahead as an Error.
        events.push(ClaudeEvent::Error(result_error_text(value, subtype)));
    }
    // `modelUsage` maps each model the turn used to its usage, `contextWindow` among it
    // (checked against the CLI, v2.1.332, 2026-12-17).
    if let Some(models) = value.get("modelUsage").and_then(Value::as_object) {
        for (model, usage) in models {
            if let Some(tokens) = usage.get("contextWindow").and_then(Value::as_u64).filter(|t| *t > 0) {
                events.push(ClaudeEvent::ContextWindow { model: model.clone(), tokens });
            }
        }
    }
    events.push(ClaudeEvent::Done { ok: !is_error, cost_usd, denied_tools: denied_tools(value) });
    events
}

/// The tool names in a result's `permission_denials` list, each once, in order.
fn denied_tools(value: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let denials = value.get("permission_denials").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    for denial in denials {
        let name = str_field(denial, "tool_name").unwrap_or("a tool").to_string();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn result_error_text(value: &Value, subtype: Option<&str>) -> String {
    if let Some(text) = str_field(value, "result").map(str::trim).filter(|t| !t.is_empty()) {
        return text.to_string();
    }
    let errors: Vec<&str> = value
        .get("errors")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !errors.is_empty() {
        return errors.join("\n");
    }
    match subtype {
        Some("error_max_turns") => "Claude stopped: the turn limit was reached".to_string(),
        Some("error_max_budget_usd") => "Claude stopped: the budget limit was reached".to_string(),
        Some(other) if other != "success" => format!("Claude stopped with an error ({other})"),
        _ => "Claude stopped with an error".to_string(),
    }
}

/// The message of a `{"type":"error", ...}` object, whichever way it is nested.
fn error_message(value: &Value) -> String {
    let error = value.get("error");
    error
        .and_then(|e| str_field(e, "message"))
        .or_else(|| error.and_then(Value::as_str))
        .or_else(|| str_field(value, "message"))
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or("Claude reported an error")
        .to_string()
}

/// `message.content` as a list of blocks; empty when it is a plain string or missing.
fn content_blocks(value: &Value) -> &[Value] {
    value
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// One line describing a tool call, e.g. the file path or the command. Empty for tools we have
/// no rule for. A file path stays whole, however long: the panel opens that file (a picture,
/// a diff), and its row cuts what does not fit anyway.
pub(crate) fn tool_summary(name: &str, input: &Value) -> String {
    if name == "AskUserQuestion" {
        // the first question; the answers replace it once given
        let first = parse_questions(input).into_iter().next().map(|q| q.question).unwrap_or_default();
        return one_line(&first, SUMMARY_CHARS);
    }
    if name == "mcp__tandom__terminal_input" {
        // what is typed: the text, then the keys pressed after it
        let keys = input.get("keys").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let keys = keys.iter().filter_map(Value::as_str).map(|key| format!("[{key}]"));
        let parts: Vec<String> = str_field(input, "text").map(str::to_string).into_iter().chain(keys).collect();
        return one_line(&parts.join(" "), SUMMARY_CHARS);
    }
    let key = match name {
        "Read" | "Edit" | "Write" | "MultiEdit" => "file_path",
        "NotebookEdit" => "notebook_path",
        "Bash" => "command",
        "Grep" | "Glob" => "pattern",
        "Task" | "Agent" => "description",
        "mcp__tandom__terminal_run" => "command",
        "mcp__tandom__terminal_stop" => "tab",
        "mcp__tandom__workspace_open" | "mcp__tandom__workspace_close" => "workspace",
        "mcp__tandom__worktree_open" | "mcp__tandom__worktree_finish" => "worktree",
        "mcp__tandom__worktree_create" => "name",
        "mcp__tandom__editor_open" | "mcp__tandom__diff_open" | "mcp__tandom__files_list" | "mcp__tandom__files_reveal" => "path",
        _ => return String::new(),
    };
    let text = str_field(input, key).unwrap_or_default();
    if key.ends_with("_path") && !text.contains('\n') {
        return text.trim().to_string();
    }
    one_line(text, SUMMARY_CHARS)
}

/// What a tool call was given, in full and over several lines, for the user to open under its
/// row: the whole command, a subagent's prompt, the lines an edit takes out ("-") and puts in
/// ("+"), the text of a new file, and for any other tool its input as "name: value" lines.
/// `None` when there is nothing the row does not say already.
pub fn tool_detail(name: &str, input: &Value) -> Option<String> {
    let edit = |edit: &Value| {
        let (old, new) = (str_field(edit, "old_string")?, str_field(edit, "new_string")?);
        // both end in a newline, as in `tool_line_counts`
        let (old, new) = (format!("{old}\n"), format!("{new}\n"));
        let diff = similar::TextDiff::from_lines(&old, &new);
        Some(diff.iter_all_changes().map(|change| format!("{} {change}", change.tag())).collect::<String>())
    };
    let text = match name {
        "Bash" => str_field(input, "command")?.to_string(),
        "Task" | "Agent" => str_field(input, "prompt")?.to_string(),
        "Write" => str_field(input, "content")?.to_string(),
        "Edit" => edit(input)?,
        "MultiEdit" => input.get("edits")?.as_array()?.iter().filter_map(edit).collect::<Vec<_>>().join("\n"),
        // its result repeats the questions, with the answers
        "AskUserQuestion" => return None,
        _ => input
            .as_object()?
            .iter()
            .filter(|(key, _)| !matches!((name, key.as_str()), ("Read", "file_path") | ("NotebookEdit", "notebook_path")))
            .map(|(key, value)| match value {
                Value::String(text) => format!("{key}: {text}"),
                Value::Array(_) | Value::Object(_) => format!("{key}: {}", serde_json::to_string_pretty(value).unwrap_or_default()),
                other => format!("{key}: {other}"),
            })
            .collect::<Vec<_>>()
            .join("\n"),
    };
    capped(&text, OUTPUT_CHARS)
}

/// The lines an `Edit`, `MultiEdit` or `Write` call adds and removes, from its input: the old and
/// new text of each edit compared line by line (the lines both keep are not counted), every line
/// of a `Write` as added. `None` for other tools and for an input without the text.
pub(crate) fn tool_line_counts(name: &str, input: &Value) -> Option<(u32, u32)> {
    fn diff(old: &str, new: &str) -> (u32, u32) {
        // both end in a newline, so that a last line the edit keeps is not counted as changed
        let (old, new) = (format!("{old}\n"), format!("{new}\n"));
        let mut counts = (0, 0);
        for change in similar::TextDiff::from_lines(&old, &new).iter_all_changes() {
            match change.tag() {
                similar::ChangeTag::Insert => counts.0 += 1,
                similar::ChangeTag::Delete => counts.1 += 1,
                similar::ChangeTag::Equal => {}
            }
        }
        counts
    }
    let edit = |edit: &Value| Some(diff(str_field(edit, "old_string")?, str_field(edit, "new_string")?));
    match name {
        "Edit" => edit(input),
        "MultiEdit" => {
            let edits = input.get("edits").and_then(Value::as_array)?;
            edits.iter().filter_map(edit).reduce(|a, b| (a.0 + b.0, a.1 + b.1))
        }
        "Write" => Some((str_field(input, "content")?.lines().count() as u32, 0)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Command line and stdin lines
// ---------------------------------------------------------------------------------------------

/// The values `--permission-mode` gets from this app, as `claude --help` (v2.1.332 and v2.1.351)
/// spells them: edits without asking, plan only, ask for everything, the CLI's own classifier
/// decides, and everything without asking ("full access"). In a `-p` run nobody can answer a
/// question, so with `manual` every call that needs approval is denied. The CLI's `dontAsk` is
/// not offered: in a `-p` run it does what `manual` does.
pub const PERMISSION_MODES: &[&str] = &["acceptEdits", "plan", "manual", "auto", "bypassPermissions"];

/// The mode that runs every tool without asking.
pub const FULL_ACCESS_MODE: &str = "bypassPermissions";

/// The levels `--effort` takes, as `claude --help` (v2.1.332) lists them, lowest first.
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// `effort` when it is one of [`EFFORTS`] (surrounding blanks and case ignored), else `None`:
/// no `--effort`, the CLI's own default.
pub fn effort_arg(effort: Option<&str>) -> Option<&'static str> {
    let effort = effort.map(str::trim)?;
    EFFORTS.iter().copied().find(|known| known.eq_ignore_ascii_case(effort))
}

/// The mode used when none, or one this app does not offer, is given.
pub const DEFAULT_PERMISSION_MODE: &str = "acceptEdits";

/// `mode` when it is one of [`PERMISSION_MODES`] (surrounding blanks ignored; `default`, the
/// older name of `manual`, is accepted), else [`DEFAULT_PERMISSION_MODE`].
pub fn permission_mode_arg(mode: Option<&str>) -> &'static str {
    let mode = mode.map(str::trim).unwrap_or_default();
    let mode = if mode == "default" { "manual" } else { mode };
    PERMISSION_MODES.iter().copied().find(|known| *known == mode).unwrap_or(DEFAULT_PERMISSION_MODE)
}

/// Environment variables that must not reach the CLI for `connection`.
///
/// With [`ClaudeConnection::Login`] the API key variables are taken away: when one is set, the
/// CLI uses it (pay per use) instead of the Claude Code login. With
/// [`ClaudeConnection::ApiKeyEnv`] nothing is removed, the CLI sees the app's environment.
pub fn env_to_remove(connection: ClaudeConnection) -> &'static [&'static str] {
    match connection {
        ClaudeConnection::Login => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
        ClaudeConnection::ApiKeyEnv => &[],
    }
}

/// Sets up who the CLI talks to and how it signs in there: Anthropic as `connection` says, or
/// DeepSeek. Fails when the key for that is missing.
pub(crate) fn apply_account(command: &mut std::process::Command, provider: Provider, connection: ClaudeConnection) -> Result<(), String> {
    let deepseek = provider == Provider::DeepSeek;
    // with Claude's own login no key may be left; the key of one is never for the other
    for name in env_to_remove(if deepseek { ClaudeConnection::Login } else { connection }) {
        command.env_remove(name);
    }
    if deepseek {
        command.envs(crate::deepseek::environment()?);
    }
    Ok(())
}

/// What a CLI process is started with, apart from the conversation and the folders. A change of
/// any of it takes a restart (with `--resume`) before the next turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    /// `--model`; `None` is the CLI's default.
    pub model: Option<String>,
    /// `--effort`, through [`effort_arg`]; `None` is the CLI's default.
    pub effort: Option<String>,
    /// `--permission-mode`, through [`permission_mode_arg`].
    pub permission_mode: Option<String>,
}

impl Launch {
    /// The launch settings of `options`, cleaned up as [`build_args_with`] would pass them.
    fn from_options(options: &ClaudeOptions) -> Launch {
        Launch {
            model: clean_model(options.model.as_deref()),
            effort: clean_effort(options.effort.as_deref()),
            permission_mode: Some(permission_mode_arg(options.permission_mode.as_deref()).to_string()),
        }
    }
}

/// The arguments for the CLI. The permission mode goes through [`permission_mode_arg`], the
/// effort through [`effort_arg`]. `system_prompt_addition` (trimmed; empty adds nothing) becomes
/// `--append-system-prompt`. `mcp_config`, the file that holds `mcp_servers` ([`McpConfigFile`]),
/// becomes `--mcp-config`, without `--strict-mcp-config` so the project's own MCP configuration
/// still applies too. `--add-dir` comes last because it takes a list.
pub fn build_args_with(
    launch: &Launch,
    resume: Option<&str>,
    add_dirs: &[PathBuf],
    system_prompt_addition: Option<&str>,
    mcp_servers: &[McpServerConfig],
    mcp_config: Option<&Path>,
    rules: &Rules,
) -> Vec<OsString> {
    let model = launch.model.as_deref();
    let permission_mode = launch.permission_mode.as_deref();
    let mut args: Vec<OsString> = [
        "-p",
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-mode",
        permission_mode_arg(permission_mode),
        // permission prompts and AskUserQuestion come to us as `can_use_tool` control requests
        "--permission-prompt-tool",
        "stdio",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push("--settings".into());
    args.push(crate::rules::settings_json(&rules.allow).into());
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        args.push("--model".into());
        args.push(model.into());
    }
    if let Some(effort) = effort_arg(launch.effort.as_deref()) {
        args.push("--effort".into());
        args.push(effort.into());
    }
    if let Some(id) = resume.filter(|id| !id.is_empty()) {
        args.push("--resume".into());
        args.push(id.into());
    }
    if let Some(addition) = system_prompt_addition.map(str::trim).filter(|a| !a.is_empty()) {
        args.push("--append-system-prompt".into());
        args.push(addition.into());
    }
    if let Some(config) = mcp_config {
        args.push("--mcp-config".into());
        args.push(config.into());
    }
    let mut disallowed = rules.deny.clone();
    // with the browser comes what it keeps: the vaults and the cookies of the user's logins
    if mcp_servers.iter().any(|s| s.enabled && s.name == crate::app_tools::SERVER_NAME) {
        disallowed.push(crate::app_tools::disallowed_tools_arg());
    }
    if !disallowed.is_empty() {
        args.push("--disallowedTools".into());
        args.push(disallowed.join(",").into());
    }
    // Tandom's own tools: which of them run without asking in this mode
    if mcp_servers.iter().any(|s| s.enabled && s.name == crate::app_tools::SERVER_NAME) {
        args.push("--allowedTools".into());
        args.push(crate::app_tools::allowed_tools_arg(own_tools_allowed(permission_mode_arg(permission_mode))).into());
    }
    for dir in add_dirs {
        args.push("--add-dir".into());
        args.push(dir.into());
    }
    args
}

/// Tandom's own tools that run without asking in `mode` (see `app_tools.rs`).
fn own_tools_allowed(mode: &str) -> &'static [&'static str] {
    match mode {
        "acceptEdits" | FULL_ACCESS_MODE => crate::app_tools::AUTO_ALLOWED,
        _ => crate::app_tools::READ_ONLY,
    }
}

/// What a session in `mode` may do with Tandom's own tools at all; the rest it asks for.
fn own_tools_access(mode: &str) -> crate::app_tools::Access {
    if mode == "plan" { crate::app_tools::Access::Look } else { crate::app_tools::Access::All }
}

/// The MCP servers of a session as a file for `--mcp-config`, which only the user can read; it is
/// removed when the session ends. Not passed as an argument: their environment holds API keys,
/// and every user of the computer can see the arguments of a running program (`ps`).
struct McpConfigFile {
    path: PathBuf,
}

impl McpConfigFile {
    /// `None` when none of `servers` is enabled.
    fn write(servers: &[McpServerConfig]) -> Result<Option<Self>, String> {
        let Some(json) = mcp_config_json(servers) else {
            return Ok(None);
        };
        let name = crate::app_tools::random_token().ok_or("No randomness for the name of the MCP configuration")?;
        let path = std::env::temp_dir().join(format!("tandom-mcp-{name}.json"));
        let file = McpConfigFile { path };
        file.ensure(&json)?;
        Ok(Some(file))
    }

    /// Writes the file when it does not hold `json`: another permission mode was chosen, or it is
    /// gone (macOS clears the temp folder of files that were not used for some days, and a session
    /// can start a new process after that).
    fn ensure(&self, json: &str) -> Result<(), String> {
        if std::fs::read_to_string(&self.path).is_ok_and(|now| now == json) {
            return Ok(());
        }
        let _ = std::fs::remove_file(&self.path);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options
            .open(&self.path)
            .and_then(|mut out| out.write_all(json.as_bytes()))
            .map_err(|e| format!("Could not write the MCP configuration {}: {e}", self.path.display()))
    }
}

impl Drop for McpConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The contents of [`McpConfigFile`] for `servers` (only the enabled ones): JSON in the standard
/// `{"mcpServers": {name: {command, args, env}}}` shape (the same shape Claude Desktop and
/// `.mcp.json` use). `None` when there is nothing enabled, so the flag is left out entirely.
fn mcp_config_json(servers: &[McpServerConfig]) -> Option<String> {
    let enabled: Vec<&McpServerConfig> = servers.iter().filter(|s| s.enabled && !s.name.trim().is_empty()).collect();
    if enabled.is_empty() {
        return None;
    }
    let servers: Map<String, Value> = enabled
        .into_iter()
        .map(|s| {
            (
                s.name.clone(),
                json!({ "command": s.command, "args": s.args, "env": s.env }),
            )
        })
        .collect();
    Some(json!({ "mcpServers": servers }).to_string())
}

/// The stdin line (without the newline) that sends `prompt` with `attachments` as one user
/// message.
///
/// Content blocks, in order: one `image` block per [`Attachment::Image`] (base64), then one
/// `text` block with the prompt. The paths of [`Attachment::File`]s are appended to that text
/// under an "Attached files:" line, one per line, absolute (a relative path is taken from `cwd`).
///
/// Errors, with a message for the user: an image over [`MAX_IMAGE_BYTES`], an empty image, an
/// image type that is not in [`IMAGE_MEDIA_TYPES`], or nothing to send at all.
pub fn user_message_line(prompt: &str, attachments: &[Attachment], cwd: &Path) -> Result<String, String> {
    let mut content: Vec<Value> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    for attachment in attachments {
        match attachment {
            Attachment::File(path) => {
                let path = if path.is_absolute() { path.clone() } else { cwd.join(path) };
                files.push(path.display().to_string());
            }
            Attachment::Image { media_type, data, name } => {
                let shown = if name.is_empty() { "The image" } else { name.as_str() };
                if !IMAGE_MEDIA_TYPES.contains(&media_type.as_str()) {
                    return Err(format!(
                        "{shown} can not be attached: {media_type} is not supported (use PNG, JPEG, GIF or WebP)"
                    ));
                }
                if data.is_empty() {
                    return Err(format!("{shown} can not be attached: it is empty"));
                }
                if data.len() > MAX_IMAGE_BYTES {
                    return Err(image_too_large(shown, data.len() as u64));
                }
                content.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": media_type,
                        "data": base64::engine::general_purpose::STANDARD.encode(data),
                    }
                }));
            }
        }
    }
    let mut text = prompt.to_string();
    if !files.is_empty() {
        if !text.trim().is_empty() {
            text.push_str("\n\n");
        }
        text.push_str("Attached files:");
        for file in &files {
            text.push_str("\n- ");
            text.push_str(file);
        }
    }
    // the API refuses an empty text block
    if !text.trim().is_empty() {
        content.push(json!({ "type": "text", "text": text }));
    }
    if content.is_empty() {
        return Err("There is nothing to send: type a message or attach a file".to_string());
    }
    Ok(json!({ "type": "user", "message": { "role": "user", "content": content } }).to_string())
}

fn image_too_large(shown: &str, bytes: u64) -> String {
    format!(
        "{shown} is too large to attach ({:.1} MB, the limit is {} MB per image)",
        bytes as f64 / 1024.0 / 1024.0,
        MAX_IMAGE_BYTES / 1024 / 1024
    )
}

/// An [`Attachment`] for the file at `path`: [`Attachment::Image`] (the bytes are read now) for
/// `.png`, `.jpg`, `.jpeg`, `.gif` and `.webp`, by extension; [`Attachment::File`] for anything
/// else. Errors when the path is not a file, can not be read, or is an image over
/// [`MAX_IMAGE_BYTES`].
pub fn attachment_from_path(path: &Path) -> Result<Attachment, String> {
    let shown = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not read {shown}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a file"));
    }
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let media_type = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return Ok(Attachment::File(path.to_path_buf())),
    };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if meta.len() > MAX_IMAGE_BYTES as u64 {
        return Err(image_too_large(&name, meta.len()));
    }
    let data = std::fs::read(path).map_err(|e| format!("Could not read {shown}: {e}"))?;
    if data.len() > MAX_IMAGE_BYTES {
        return Err(image_too_large(&name, data.len() as u64));
    }
    Ok(Attachment::Image { media_type: media_type.to_string(), data: data.into(), name })
}

/// The stdin line (without the newline) that asks the CLI to end the current turn.
fn interrupt_line(request_id: &str) -> String {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "interrupt", "cancel_queued": true }
    })
    .to_string()
}

/// The stdin line (without the newline) that answers a `can_use_tool` control request (see the
/// module docs' "Permissions" section): `allow` runs the call with `input` sent back unchanged,
/// else Claude is told the user did not allow it.
/// With `always`, what those rules say is allowed for the rest of the session.
fn permission_response_line(request_id: &str, allow: bool, input: &Value, always: &[String]) -> String {
    let response = if allow && !always.is_empty() {
        json!({ "behavior": "allow", "updatedInput": input, "updatedPermissions": crate::rules::for_session(always) })
    } else if allow {
        json!({ "behavior": "allow", "updatedInput": input })
    } else {
        json!({ "behavior": "deny", "message": "The user did not allow this tool call." })
    };
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response }
    })
    .to_string()
}

/// The stdin line (without the newline) that answers an `AskUserQuestion` request (see the
/// module docs' "Questions" section): `Some` allows the call with `input` plus the answers, keyed
/// by question; `None` denies it.
fn questions_response_line(request_id: &str, input: &Value, answers: Option<&[(String, String)]>) -> String {
    let response = match answers {
        Some(answers) => {
            let mut updated = input.as_object().cloned().unwrap_or_default();
            let answers: Map<String, Value> =
                answers.iter().map(|(question, answer)| (question.clone(), Value::from(answer.as_str()))).collect();
            updated.insert("answers".into(), Value::Object(answers));
            json!({ "behavior": "allow", "updatedInput": updated })
        }
        None => json!({ "behavior": "deny", "message": "The user dismissed the questions without answering." }),
    };
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response }
    })
    .to_string()
}

// ---------------------------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------------------------

type Callback = Arc<dyn Fn(ClaudeEvent) + Send + Sync>;

/// A running Claude Code CLI process for one conversation; [`crate::api::ClaudeSession`] wraps it.
///
/// `on_event` is called on background threads, one call at a time and in order. It may call
/// [`Session::send`] and [`Session::stop`]. Dropping the session stops the process.
pub struct Session {
    shared: Arc<Shared>,
}

struct Config {
    program: PathBuf,
    /// Arguments before those of [`build_args_with`]. Tests run the fake CLI as `sh <script>`.
    pre_args: Vec<OsString>,
    interrupt_grace: Duration,
}

struct Shared {
    config: Config,
    cwd: PathBuf,
    add_dirs: Vec<PathBuf>,
    provider: Provider,
    connection: ClaudeConnection,
    /// Fixed for the session's whole life, like `add_dirs`: see [`ClaudeOptions::system_prompt_addition`].
    system_prompt_addition: Option<String>,
    /// Fixed for the session's whole life, like `add_dirs`: see [`ClaudeOptions::mcp_servers`].
    mcp_servers: Vec<McpServerConfig>,
    /// `mcp_servers` as the CLI reads them; there for as long as a process may be started.
    mcp_config: Option<McpConfigFile>,
    on_event: Callback,
    state: Mutex<State>,
    /// Signalled whenever `state` changes in a way a waiting thread cares about.
    changed: Condvar,
    /// Held while events are handed to `on_event`, so calls never overlap. Lock order: `emit`
    /// before `state`; `state` is never held during a callback.
    emit: Mutex<()>,
    /// The first session id we learned; what [`Session::session_id`] returns.
    first_id: OnceLock<String>,
}

struct State {
    /// The live process. `None` after it exited or was killed.
    process: Option<Process>,
    next_generation: u64,
    /// A turn is running (a prompt was sent or output is arriving, and no result yet).
    busy: bool,
    /// `stop` was called and the turn's result has not arrived yet.
    interrupted: bool,
    /// We killed the process ourselves; the next `send` starts a new one with `--resume`.
    restart_on_send: bool,
    /// The session was dropped.
    closed: bool,
    last_session_id: Option<String>,
    /// The model id the CLI last reported in `init`; what `SessionStarted` was last emitted with.
    reported_model: Option<String>,
    /// The model, effort and permission mode the user wants.
    launch: Launch,
    /// [`ClaudeOptions::rules`] and what was allowed for good since, for a process started again.
    rules: Rules,
    /// What the live process was started with.
    process_launch: Launch,
    next_request: u64,
    watchdogs: Vec<JoinHandle<()>>,
}

struct Process {
    /// Tells this process apart from an earlier one whose reader thread is still finishing.
    generation: u64,
    child: Child,
    stdin: Sender<String>,
    reader: JoinHandle<()>,
}

impl Session {
    /// Starts the CLI in `cwd` (the ticket folder) with `--add-dir` for each of
    /// `options.add_dirs`, `--model` when `options.model` is set and `--resume <id>` when
    /// `options.resume` is set.
    ///
    /// With `resume`, `SessionStarted` is emitted at once. Without it, it is emitted when the
    /// CLI reports its id (possibly only after the first `send`, see the module docs).
    pub fn start(
        cwd: &Path,
        options: &ClaudeOptions,
        on_event: impl Fn(ClaudeEvent) + Send + Sync + 'static,
    ) -> Result<Session, String> {
        let program = match &options.program {
            Some(program) => program.clone(),
            None => crate::env::find("claude").ok_or_else(|| NOT_FOUND.to_string())?,
        };
        Session::start_with_program(&program, cwd, options, on_event)
    }

    /// Like [`Session::start`], with the CLI at `program` instead of the `claude` on the PATH.
    pub fn start_with_program(
        program: &Path,
        cwd: &Path,
        options: &ClaudeOptions,
        on_event: impl Fn(ClaudeEvent) + Send + Sync + 'static,
    ) -> Result<Session, String> {
        let config =
            Config { program: program.to_path_buf(), pre_args: Vec::new(), interrupt_grace: INTERRUPT_GRACE };
        Session::start_with_config(config, cwd, options, Arc::new(on_event))
    }

    fn start_with_config(
        config: Config,
        cwd: &Path,
        options: &ClaudeOptions,
        on_event: Callback,
    ) -> Result<Session, String> {
        if !cwd.is_dir() {
            return Err(format!("Folder not found: {}", cwd.display()));
        }
        let resume = options.resume.clone().filter(|id| !id.is_empty());
        let shared = Arc::new(Shared {
            config,
            cwd: cwd.to_path_buf(),
            add_dirs: options.add_dirs.clone(),
            provider: options.provider,
            connection: options.connection,
            system_prompt_addition: options.system_prompt_addition.clone().filter(|a| !a.trim().is_empty()),
            mcp_servers: options.mcp_servers.clone(),
            mcp_config: McpConfigFile::write(&options.mcp_servers)?,
            on_event,
            state: Mutex::new(State {
                process: None,
                next_generation: 0,
                busy: false,
                interrupted: false,
                restart_on_send: false,
                closed: false,
                last_session_id: resume.clone(),
                reported_model: None,
                launch: Launch::from_options(options),
                rules: options.rules.clone(),
                process_launch: Launch::default(),
                next_request: 0,
                watchdogs: Vec::new(),
            }),
            changed: Condvar::new(),
            emit: Mutex::new(()),
            first_id: OnceLock::new(),
        });
        {
            let mut state = lock(&shared.state);
            spawn_process(&shared, &mut state, resume.as_deref())?;
        }
        if let Some(id) = resume {
            let _ = shared.first_id.set(id.clone());
            let _emit = lock(&shared.emit);
            (shared.on_event)(ClaudeEvent::SessionStarted { session_id: id, model: None });
        }
        Ok(Session { shared })
    }

    /// Sends a user prompt with its attachments (see [`user_message_line`]). Returns at once;
    /// the answer arrives through `on_event`, ending with `Done` or `Error`.
    ///
    /// Fails, sending nothing, when an attachment is refused or the process has exited by
    /// itself. After `stop` had to kill the process, or when [`Session::set_model`],
    /// [`Session::set_effort`] or [`Session::set_permission_mode`] changed what the process runs
    /// with and no turn is running, this first starts a new process that resumes the
    /// conversation.
    pub fn send(&self, prompt: &str, attachments: &[Attachment]) -> Result<(), String> {
        let line = user_message_line(prompt, attachments, &self.shared.cwd)?;
        let mut retired = None;
        let stdin = {
            let mut state = lock(&self.shared.state);
            if state.process.is_some() && !state.busy && state.launch != state.process_launch {
                // Another model, effort or mode was chosen: this process makes way for one with
                // --resume.
                retired = state.process.take();
                state.restart_on_send = true;
            }
            if state.process.is_none() {
                if !state.restart_on_send {
                    return Err("Claude is not running (the process has exited)".to_string());
                }
                let resume = state.last_session_id.clone();
                if let Err(e) = spawn_process(&self.shared, &mut state, resume.as_deref()) {
                    drop(state);
                    retire(retired);
                    return Err(e);
                }
                state.restart_on_send = false;
            }
            state.busy = true;
            match &state.process {
                Some(process) => process.stdin.clone(),
                None => return Err("Claude is not running".to_string()),
            }
        };
        retire(retired);
        stdin.send(line).map_err(|_| {
            lock(&self.shared.state).busy = false;
            "Could not send the prompt, Claude has exited".to_string()
        })
    }

    /// Chooses the model for the following turns; `None` (or an empty name) is the CLI's
    /// default. Returns at once and starts nothing: the next [`Session::send`] that is made while
    /// no turn runs restarts the CLI with `--resume` and the new `--model`. A prompt sent while
    /// a turn is still running is queued in the running process and so still uses the old model.
    pub fn set_model(&self, model: Option<String>) {
        lock(&self.shared.state).launch.model = clean_model(model.as_deref());
    }

    /// The model chosen with `start` or [`Session::set_model`]; `None` is the CLI's default.
    pub fn model(&self) -> Option<String> {
        lock(&self.shared.state).launch.model.clone()
    }

    /// Chooses the effort for the following turns, like [`Session::set_model`]: the next send
    /// made while no turn runs restarts the CLI with `--resume` and the new `--effort`. `None`,
    /// or a level that is not in [`EFFORTS`], is the CLI's default.
    pub fn set_effort(&self, effort: Option<String>) {
        lock(&self.shared.state).launch.effort = clean_effort(effort.as_deref());
    }

    /// The effort chosen with `start` or [`Session::set_effort`]; `None` is the CLI's default.
    pub fn effort(&self) -> Option<String> {
        lock(&self.shared.state).launch.effort.clone()
    }

    /// Chooses the permission mode for the following turns, like [`Session::set_model`]: the
    /// next send made while no turn runs restarts the CLI with `--resume` and the new
    /// `--permission-mode`. Goes through [`permission_mode_arg`].
    pub fn set_permission_mode(&self, mode: Option<String>) {
        lock(&self.shared.state).launch.permission_mode = Some(permission_mode_arg(mode.as_deref()).to_string());
    }

    /// The permission mode the following turns run with, as passed to the CLI.
    pub fn permission_mode(&self) -> String {
        permission_mode_arg(lock(&self.shared.state).launch.permission_mode.as_deref()).to_string()
    }

    /// Interrupts the current turn (a `Done { ok: false, .. }` follows) or does nothing when idle.
    /// Returns at once.
    pub fn stop(&self) {
        let shared = &self.shared;
        let (stdin, generation, request_id) = {
            let mut state = lock(&shared.state);
            if state.closed || !state.busy || state.interrupted {
                return;
            }
            let Some(process) = &state.process else {
                return;
            };
            let found = (process.stdin.clone(), process.generation);
            state.interrupted = true;
            state.next_request += 1;
            (found.0, found.1, format!("ws-interrupt-{}", state.next_request))
        };
        let asked = stdin.send(interrupt_line(&request_id)).is_ok();
        let grace = if asked { shared.config.interrupt_grace } else { Duration::ZERO };

        let for_thread = shared.clone();
        let watchdog = std::thread::Builder::new()
            .name("claude-stop".into())
            .spawn(move || for_thread.kill_unless_stopped(generation, grace));
        match watchdog {
            Ok(handle) => {
                let mut state = lock(&shared.state);
                state.watchdogs.retain(|w| !w.is_finished());
                state.watchdogs.push(handle);
            }
            // No thread to wait on: stop the hard way now.
            Err(_) => shared.kill_turn(generation),
        }
    }

    /// Answers a `can_use_tool` control request reported as [`ClaudeEvent::PermissionRequest`]
    /// (see the module docs' "Permissions" section): `allow` lets the call run, with `input` sent
    /// back unchanged; otherwise Claude is told the user did not allow it and carries on. Returns
    /// at once; does nothing if the process has since exited or restarted (the request_id was for
    /// an earlier one) — the request is then simply never answered.
    pub fn respond_permission(&self, request_id: &str, allow: bool, input: &Value) {
        self.answer_permission(permission_response_line(request_id, allow, input, &[]));
    }

    /// Lets the call run, and what `rules` say for as long as this session lives.
    pub fn always_allow(&self, request_id: &str, input: &Value, rules: &[String]) {
        lock(&self.shared.state).rules.allow.extend(rules.iter().cloned());
        self.answer_permission(permission_response_line(request_id, true, input, rules));
    }

    fn answer_permission(&self, line: String) {
        let stdin = {
            let state = lock(&self.shared.state);
            let Some(process) = &state.process else {
                return;
            };
            process.stdin.clone()
        };
        let _ = stdin.send(line);
    }

    /// Answers an `AskUserQuestion` request reported as [`ClaudeEvent::Questions`] (see the
    /// module docs' "Questions" section): `Some` gives Claude the answers, keyed by question
    /// text; `None` tells it the user did not answer. Like [`Session::respond_permission`] it
    /// returns at once and does nothing once the process has exited or restarted.
    pub fn answer_questions(&self, request_id: &str, input: &Value, answers: Option<&[(String, String)]>) {
        let stdin = {
            let state = lock(&self.shared.state);
            let Some(process) = &state.process else {
                return;
            };
            process.stdin.clone()
        };
        let _ = stdin.send(questions_response_line(request_id, input, answers));
    }

    /// True when the CLI process is gone and the next [`Session::send`] would fail: it exited or
    /// crashed by itself. False while it runs, and also after `stop` or a model change took it
    /// down on purpose (then `send` starts a new one). When an `Error` event is being handled
    /// this already tells whether the process died (no `Done` follows) or only the turn failed.
    pub fn has_exited(&self) -> bool {
        let state = lock(&self.shared.state);
        state.process.is_none() && !state.restart_on_send
    }

    /// The session id for `resume` next time: the one given to `start`, else the first one the
    /// CLI reported. `None` until it is known: for a new conversation the id arrives later, as
    /// the `SessionStarted` event.
    pub fn provider(&self) -> Provider {
        self.shared.provider
    }

    pub fn session_id(&self) -> Option<String> {
        self.shared.first_id.get().cloned()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let (process, watchdogs) = {
            let mut state = lock(&self.shared.state);
            state.closed = true;
            self.shared.changed.notify_all();
            (state.process.take(), std::mem::take(&mut state.watchdogs))
        };
        if let Some(process) = process {
            process.shut_down();
        }
        for watchdog in watchdogs {
            join_within(watchdog, TERM_GRACE + Duration::from_secs(1));
        }
    }
}

impl Process {
    /// Closes stdin, stops the process and waits for its reader thread.
    fn shut_down(self) {
        let Process { child, stdin, reader, .. } = self;
        drop(stdin);
        terminate_owned(child);
        // Normally immediate: the reader sees end-of-file. Not waited for without limit, because
        // a grandchild that inherited the pipe could keep it open.
        join_within(reader, Duration::from_secs(2));
    }
}

impl Shared {
    /// Passes the events of one stdout line of process `generation` to the callback. False when
    /// that process is no longer the live one (its output is dropped).
    fn dispatch(&self, generation: u64, events: Vec<ClaudeEvent>) -> bool {
        let _emit = lock(&self.emit);
        let mut out = Vec::with_capacity(events.len());
        {
            let mut state = lock(&self.state);
            if state.process.as_ref().map(|p| p.generation) != Some(generation) {
                return false;
            }
            let ends_interrupted_turn =
                state.interrupted && events.iter().any(|e| matches!(e, ClaudeEvent::Done { .. }));
            for event in events {
                match event {
                    ClaudeEvent::SessionStarted { session_id, model } => {
                        // init can be printed again (every turn, or after a restart): only a
                        // new id or a newly reported / changed model is news.
                        let same_id = state.last_session_id.as_deref() == Some(session_id.as_str());
                        let model_news = model.is_some() && model != state.reported_model;
                        if same_id && !model_news {
                            continue;
                        }
                        if model.is_some() {
                            state.reported_model = model.clone();
                        }
                        state.last_session_id = Some(session_id.clone());
                        let _ = self.first_id.set(session_id.clone());
                        out.push(ClaudeEvent::SessionStarted { session_id, model });
                    }
                    ClaudeEvent::Done { ok, cost_usd, denied_tools } => {
                        state.busy = false;
                        state.interrupted = false;
                        // the CLI counts with Claude's prices
                        let cost_usd = cost_usd.filter(|_| self.provider == Provider::Claude);
                        out.push(ClaudeEvent::Done { ok: ok && !ends_interrupted_turn, cost_usd, denied_tools });
                    }
                    // The error text of a turn the user stopped is not news.
                    ClaudeEvent::Error(_) if ends_interrupted_turn => {}
                    ClaudeEvent::Error(message) => out.push(ClaudeEvent::Error(message)),
                    other => {
                        // Output of the conversation means a turn runs, also one we did not start
                        // (a queued prompt). News of a background task does not: it comes between
                        // turns too, and a session that counts as busy keeps its old settings.
                        state.busy |= is_turn_output(&other);
                        out.push(other);
                    }
                }
            }
            self.changed.notify_all();
        }
        for event in out {
            (self.on_event)(event);
        }
        true
    }

    /// Runs on the reader thread when stdout of process `generation` ends.
    fn process_ended(&self, generation: u64, stderr: Arc<Mutex<Vec<u8>>>, stderr_thread: Option<JoinHandle<()>>) {
        let (process, was_busy) = {
            let mut state = lock(&self.state);
            if state.process.as_ref().map(|p| p.generation) != Some(generation) {
                return; // we stopped it ourselves; whoever did reports it
            }
            let was_busy = state.busy;
            state.busy = false;
            state.interrupted = false;
            self.changed.notify_all();
            (state.process.take(), was_busy)
        };
        let Some(Process { mut child, stdin, .. }) = process else {
            return;
        };
        drop(stdin);
        let status = match child.wait_timeout(Duration::from_secs(5)) {
            Ok(Some(status)) => Some(status),
            _ => {
                let _ = child.kill();
                child.wait().ok()
            }
        };
        if let Some(handle) = stderr_thread {
            join_within(handle, Duration::from_millis(500));
        }
        let stderr_text = String::from_utf8_lossy(&lock(&stderr)).trim().to_string();

        let message = match status {
            Some(status) if status.success() => {
                was_busy.then(|| "Claude exited before the turn was finished".to_string())
            }
            Some(status) if stderr_text.is_empty() => Some(format!("Claude exited unexpectedly ({status})")),
            None if stderr_text.is_empty() => Some("Claude exited unexpectedly".to_string()),
            _ => Some(stderr_text),
        };
        if let Some(message) = message {
            let _emit = lock(&self.emit);
            (self.on_event)(ClaudeEvent::Error(message));
        }
    }

    /// Runs on a watchdog thread after `stop`: waits up to `grace` for the turn's result, then
    /// kills the process.
    fn kill_unless_stopped(&self, generation: u64, grace: Duration) {
        let deadline = Instant::now() + grace;
        let mut state = lock(&self.state);
        loop {
            let same_process = state.process.as_ref().map(|p| p.generation) == Some(generation);
            if state.closed || !state.interrupted || !same_process {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            state = match self.changed.wait_timeout(state, deadline - now) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        drop(state);
        self.kill_turn(generation);
    }

    /// Kills process `generation` if its interrupted turn is still running, and reports the turn
    /// as ended.
    fn kill_turn(&self, generation: u64) {
        let emit = lock(&self.emit);
        let process = {
            let mut state = lock(&self.state);
            let same_process = state.process.as_ref().map(|p| p.generation) == Some(generation);
            if state.closed || !state.interrupted || !same_process {
                return;
            }
            state.busy = false;
            state.interrupted = false;
            state.restart_on_send = true;
            self.changed.notify_all();
            state.process.take()
        };
        (self.on_event)(ClaudeEvent::ProcessReplaced);
        (self.on_event)(ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() });
        drop(emit);
        if let Some(process) = process {
            process.shut_down();
        }
    }
}

/// Whether `event` only comes while a turn runs.
fn is_turn_output(event: &ClaudeEvent) -> bool {
    match event {
        ClaudeEvent::TurnBegan | ClaudeEvent::TextDelta(_) | ClaudeEvent::Text(_) => true,
        // of a subagent, perhaps one in the background
        ClaudeEvent::ToolUse { parent, .. } => parent.is_none(),
        _ => false,
    }
}

/// Starts the CLI and its reader threads, and makes it the live process in `state`.
fn spawn_process(shared: &Arc<Shared>, state: &mut State, resume: Option<&str>) -> Result<(), String> {
    let config = &shared.config;
    if let Some(file) = &shared.mcp_config {
        let mode = permission_mode_arg(state.launch.permission_mode.as_deref());
        let servers = crate::app_tools::limited(&shared.mcp_servers, own_tools_access(mode));
        file.ensure(&mcp_config_json(&servers).unwrap_or_default())?;
    }
    let mut command = crate::env::command(&config.program);
    command
        .args(&config.pre_args)
        .args(build_args_with(
            &state.launch,
            resume,
            &shared.add_dirs,
            shared.system_prompt_addition.as_deref(),
            &shared.mcp_servers,
            shared.mcp_config.as_ref().map(|file| file.path.as_path()),
            &state.rules,
        ))
        .current_dir(&shared.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_account(&mut command, shared.provider, shared.connection)?;
    // without it the CLI offers the current models no task list in a `-p` run
    command.env(crate::todos::ENABLE_ENV, "1");
    command.envs(crate::isolate::variables(&shared.cwd));
    crate::browser_shim::apply(&mut command);
    let mut child = command.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            NOT_FOUND.to_string()
        } else {
            format!("Could not start Claude ({}): {e}", config.program.display())
        }
    })?;

    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        terminate_owned(child);
        return Err("Could not start Claude: no pipes to the process".to_string());
    };
    let stderr = child.stderr.take();

    let stdin = match line_writer(stdin) {
        Ok(lines) => lines,
        Err(e) => {
            terminate_owned(child);
            return Err(format!("Could not start Claude: {e}"));
        }
    };

    state.next_generation += 1;
    let generation = state.next_generation;

    let stderr_buffer = Arc::new(Mutex::new(Vec::new()));
    let stderr_thread = stderr.and_then(|stderr| {
        let buffer = stderr_buffer.clone();
        std::thread::Builder::new().name("claude-stderr".into()).spawn(move || collect_stderr(stderr, &buffer)).ok()
    });

    let for_thread = shared.clone();
    let reader = std::thread::Builder::new()
        .name("claude-stdout".into())
        .spawn(move || read_stdout(&for_thread, generation, stdout, stderr_buffer, stderr_thread));
    let reader = match reader {
        Ok(handle) => handle,
        Err(e) => {
            drop(stdin);
            terminate_owned(child);
            return Err(format!("Could not start Claude: {e}"));
        }
    };

    // The reader thread waits for the state lock our caller holds, so it sees this process.
    state.process = Some(Process { generation, child, stdin, reader });
    state.process_launch = state.launch.clone();
    Ok(())
}

/// An effort as given by the UI: one of [`EFFORTS`], else `None`.
fn clean_effort(effort: Option<&str>) -> Option<String> {
    effort_arg(effort).map(String::from)
}

/// Shuts down a process that was replaced, on its own thread so the caller does not wait for it.
/// Its reader thread stays quiet: output of a process that is no longer the live one is dropped.
fn retire(process: Option<Process>) {
    let Some(process) = process else {
        return;
    };
    // If no thread can be started the process is only dropped: its stdin closes and the CLI
    // exits at end-of-input.
    let _ = std::thread::Builder::new().name("claude-retire".into()).spawn(move || process.shut_down());
}

/// The reader thread: parses stdout lines until end-of-file, then reports how the process ended.
fn read_stdout(
    shared: &Shared,
    generation: u64,
    stdout: ChildStdout,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_thread: Option<JoinHandle<()>>,
) {
    // Before anything the new process says. Told from here, as `send` may be called by `on_event`.
    if generation > 1 {
        shared.dispatch(generation, vec![ClaudeEvent::ProcessReplaced]);
    }
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Lossy, so one bad byte does not end the session.
        let events = parse_line(&String::from_utf8_lossy(&line));
        if !events.is_empty() && !shared.dispatch(generation, events) {
            break;
        }
    }
    drop(reader);
    shared.process_ended(generation, stderr, stderr_thread);
}

/// A thread that writes the lines it is sent to `stdin`, so that nobody who sends one waits for
/// the CLI to read it: a prompt with a picture is far larger than a pipe holds, and a CLI that
/// just started reads nothing yet. Stdin closes when the sender is dropped.
pub(crate) fn line_writer(mut stdin: ChildStdin) -> std::io::Result<Sender<String>> {
    let (sender, lines) = channel::<String>();
    std::thread::Builder::new().name("claude-stdin".into()).spawn(move || {
        for mut line in lines {
            line.push('\n');
            // The CLI is gone: its reader thread tells.
            if stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                return;
            }
        }
    })?;
    Ok(sender)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// [`build_args_with`] with the default permission mode and effort.
    fn build_args(model: Option<&str>, resume: Option<&str>, add_dirs: &[PathBuf]) -> Vec<OsString> {
        build_args_with(&Launch { model: model.map(String::from), ..Launch::default() }, resume, add_dirs, None, &[], None, &Rules::default())
    }

    // -- parser --------------------------------------------------------------------------------

    const INIT: &str = r#"{"type":"system","subtype":"init","cwd":"/Users/t/PhpstormProjects/acme/LOGIN-42","session_id":"0b1f3c1e-8f5a-4c59-9d0e-2f6a7c1d9e11","tools":["Task","Bash","Glob","Grep","Read","Edit","Write"],"mcp_servers":[],"model":"claude-sonnet-4-5","permissionMode":"acceptEdits","slash_commands":["review"],"apiKeySource":"none","capabilities":["interrupt_receipt_v1","interrupt_cancel_queued_v1"],"claude_code_version":"2.1.351","uuid":"5d0c9a0e-0000-4000-8000-000000000001"}"#;

    fn delta(text_json: &str) -> String {
        format!(
            r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":{text_json}}}}},"session_id":"s1","parent_tool_use_id":null,"uuid":"u1"}}"#
        )
    }

    fn assistant(content_json: &str, parent: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"id":"msg_01","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":{content_json},"stop_reason":null,"stop_sequence":null}},"parent_tool_use_id":{parent},"session_id":"s1","uuid":"u2"}}"#
        )
    }

    fn tool_use(name: &str, input_json: &str) -> Vec<ClaudeEvent> {
        let content = format!(r#"[{{"type":"tool_use","id":"toolu_01","name":"{name}","input":{input_json}}}]"#);
        // `tool_detail` has a test of its own
        let mut events = parse_line(&assistant(&content, "null"));
        for event in &mut events {
            if let ClaudeEvent::ToolUse { detail, .. } = event {
                *detail = None;
            }
        }
        events
    }

    #[test]
    fn tool_details() {
        let detail = |name: &str, input: Value| tool_detail(name, &input);
        let long = format!("cd backend &&\n  php artisan test {}", "--filter=LoginTest ".repeat(20).trim());
        assert_eq!(detail("Bash", json!({"command": long, "description": "Test"})), Some(long.clone()));
        assert_eq!(detail("Agent", json!({"description": "Look", "prompt": "Find it.\nReport."})).as_deref(), Some("Find it.\nReport."));
        assert_eq!(detail("Edit", json!({"old_string": "a\nb", "new_string": "a\nc"})).as_deref(), Some("  a\n- b\n+ c"));
        assert_eq!(detail("Write", json!({"file_path": "/a", "content": "x\ny\n"})).as_deref(), Some("x\ny"));
        assert_eq!(detail("Read", json!({"file_path": "/a"})), None);
        assert_eq!(detail("Read", json!({"file_path": "/a", "limit": 5})).as_deref(), Some("limit: 5"));
        assert_eq!(detail("mcp__docs__search", json!({"query": "rust"})).as_deref(), Some("query: rust"));
        assert_eq!(detail("Bash", Value::Null), None);
        assert_eq!(detail("Other", json!({})), None);
    }

    fn tool(name: &str, summary: &str) -> Vec<ClaudeEvent> {
        vec![ClaudeEvent::ToolUse { name: name.into(), summary: summary.into(), id: Some("toolu_01".into()), parent: None, lines: None, detail: None }]
    }

    fn edited(name: &str, summary: &str, lines: (u32, u32)) -> Vec<ClaudeEvent> {
        vec![ClaudeEvent::ToolUse { name: name.into(), summary: summary.into(), id: Some("toolu_01".into()), parent: None, lines: Some(lines), detail: None }]
    }

    #[test]
    fn edit_line_counts() {
        let counts = |name: &str, input: &str| tool_line_counts(name, &serde_json::from_str(input).unwrap());
        // lines both sides keep are not counted
        assert_eq!(counts("Edit", r#"{"old_string":"a\nb\nc","new_string":"a\nB\nc\nd"}"#), Some((2, 1)));
        assert_eq!(counts("MultiEdit", r#"{"edits":[{"old_string":"a","new_string":"b"},{"old_string":"x\ny","new_string":"x"}]}"#), Some((1, 2)));
        assert_eq!(counts("Write", r#"{"content":"one\ntwo\n"}"#), Some((2, 0)));
        assert_eq!(counts("Edit", r#"{"old_string":"a"}"#), None);
        assert_eq!(counts("Bash", r#"{"command":"ls"}"#), None);
    }

    /// The result of a call that printed `output`; short and on one line, it is also the
    /// `reason` of a failed one.
    fn result(ok: bool, output: &str, id: &str) -> ClaudeEvent {
        ClaudeEvent::ToolResult {
            ok,
            server_url: None,
            reason: (!ok).then(|| output.into()),
            output: Some(output.into()),
            id: Some(id.into()),
        }
    }

    fn user(content_json: &str) -> String {
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":{content_json}}},"parent_tool_use_id":null,"session_id":"s1","uuid":"u3"}}"#
        )
    }

    #[test]
    fn init_gives_session_started() {
        assert_eq!(
            parse_line(INIT),
            vec![ClaudeEvent::SessionStarted {
                session_id: "0b1f3c1e-8f5a-4c59-9d0e-2f6a7c1d9e11".into(),
                model: Some("claude-sonnet-4-5".into())
            }, ClaudeEvent::Commands(vec!["review".into()]), ClaudeEvent::TurnBegan]
        );
        // the commands that need a terminal are left out; a line without the list says nothing
        let line = r#"{"type":"system","subtype":"init","slash_commands":["deploy","focus","clock:clock","",7],"terminal_slash_commands":["focus"]}"#;
        assert_eq!(
            parse_line(line),
            vec![ClaudeEvent::Commands(vec!["deploy".into(), "clock:clock".into()]), ClaudeEvent::TurnBegan]
        );
        assert_eq!(parse_line(r#"{"type":"system","subtype":"init","slash_commands":"all"}"#), vec![ClaudeEvent::TurnBegan]);
        // no model, an empty one or one that is not a string: the id is still reported
        for line in [
            r#"{"type":"system","subtype":"init","session_id":"s1"}"#,
            r#"{"type":"system","subtype":"init","session_id":"s1","model":" "}"#,
            r#"{"type":"system","subtype":"init","session_id":"s1","model":{"id":"x"}}"#,
        ] {
            assert_eq!(parse_line(line), vec![ClaudeEvent::SessionStarted { session_id: "s1".into(), model: None }, ClaudeEvent::TurnBegan], "{line}");
        }
        // without a usable id it still starts a turn
        for line in [
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"system","subtype":"init","session_id":""}"#,
            r#"{"type":"system","subtype":"init","session_id":42}"#,
        ] {
            assert_eq!(parse_line(line), vec![ClaudeEvent::TurnBegan], "{line}");
        }
    }

    #[test]
    fn the_answer_to_initialize_gives_the_catalog() {
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"catalog","response":{"commands":[
            {"name":"code-review","description":"A long story","menuDescription":"Review the diff","argumentHint":"[low|high]","aliases":["review"],"builtin":true},
            {"name":"design:ux-copy","description":"Write\n  copy","argumentHint":""},{"name":"two words"},{"description":"no name"},7],
            "agents":[{"name":"Explore","description":"Search"},{"name":""}]}}}"#
            .replace('\n', " ");
        let command = |name: &str, description: &str, hint: &str, aliases: &[&str]| SlashCommand {
            name: name.into(),
            description: description.into(),
            hint: hint.into(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
        };
        assert_eq!(
            parse_catalog(&line),
            Some(Catalog {
                commands: vec![
                    command("code-review", "Review the diff", "[low|high]", &["review"]),
                    command("design:ux-copy", "Write copy", "", &[]),
                ],
                agents: vec![AgentEntry { name: "Explore".into(), description: "Search".into() }],
            })
        );
        for other in ["", "no json", r#"{"type":"system","subtype":"init"}"#, r#"{"type":"control_response","response":{"subtype":"error","error":"x"}}"#] {
            assert_eq!(parse_catalog(other), None, "{other}");
        }
    }

    #[test]
    fn other_system_lines_give_nothing() {
        for line in [
            r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":1000,"error_status":529,"error":"overloaded","uuid":"u","session_id":"s1"}"#,
            r#"{"type":"system","subtype":"status","status":"requesting","session_id":"s1"}"#,
            r#"{"type":"system","subtype":"permission_denied","tool_name":"Bash","session_id":"s1"}"#,
            r#"{"type":"system","subtype":"hook_started","hook_name":"SessionStart","session_id":"s1"}"#,
            r#"{"type":"system","session_id":"s1"}"#,
        ] {
            assert_eq!(parse_line(line), vec![], "{line}");
        }
    }

    #[test]
    fn text_delta_gives_text_delta() {
        assert_eq!(parse_line(&delta(r#""Let me look ""#)), vec![ClaudeEvent::TextDelta("Let me look ".into())]);
        // whitespace-only deltas matter (newlines between paragraphs)
        assert_eq!(parse_line(&delta(r#""\n\n""#)), vec![ClaudeEvent::TextDelta("\n\n".into())]);
        assert_eq!(parse_line(&delta(r#""""#)), vec![]);
    }

    #[test]
    fn other_stream_events_give_nothing() {
        for event in [
            r#"{"type":"message_start","message":{"id":"msg_01","role":"assistant","content":[]}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"file_path\":"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":7}}"#,
            r#"{"type":"content_block_delta","index":0}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}"#,
            r#"{"type":"message_stop"}"#,
            r#"{"type":"ping"}"#,
            r#"{}"#,
            r#""text_delta""#,
        ] {
            let line = format!(r#"{{"type":"stream_event","event":{event},"session_id":"s1","parent_tool_use_id":null}}"#);
            assert_eq!(parse_line(&line), vec![], "{event}");
        }
        assert_eq!(parse_line(r#"{"type":"stream_event","session_id":"s1"}"#), vec![]);
    }

    #[test]
    fn stream_error_event_gives_error() {
        let line = r#"{"type":"stream_event","event":{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}},"session_id":"s1"}"#;
        assert_eq!(parse_line(line), vec![ClaudeEvent::Error("Overloaded".into())]);
    }

    #[test]
    fn assistant_text_gives_text() {
        let line = assistant(r#"[{"type":"text","text":"Let me look at the code."}]"#, "null");
        assert_eq!(parse_line(&line), vec![ClaudeEvent::Text("Let me look at the code.".into())]);
    }

    #[test]
    fn assistant_blocks_keep_their_order() {
        let content = r#"[
            {"type":"thinking","thinking":"The user wants the version.","signature":"abc"},
            {"type":"text","text":"I'll check."},
            {"type":"tool_use","id":"toolu_01","name":"Read","input":{"file_path":"/p/acme/main/backend/composer.json"}},
            {"type":"text","text":""},
            {"type":"tool_use","id":"toolu_02","name":"Bash","input":{"command":"git status","description":"Show status"}},
            {"type":"server_tool_use","id":"x","name":"web_search","input":{}},
            "not a block",
            {"no":"type"}
        ]"#
        .replace('\n', " ");
        assert_eq!(
            parse_line(&assistant(&content, "null")),
            vec![
                ClaudeEvent::Text("I'll check.".into()),
                ClaudeEvent::ToolUse { name: "Read".into(), summary: "/p/acme/main/backend/composer.json".into(), id: Some("toolu_01".into()), parent: None, lines: None, detail: None },
                ClaudeEvent::ToolUse { name: "Bash".into(), summary: "git status".into(), id: Some("toolu_02".into()), parent: None, lines: None, detail: Some("git status".into()) },
            ]
        );
    }

    #[test]
    fn assistant_without_blocks_gives_nothing() {
        assert_eq!(parse_line(&assistant("[]", "null")), vec![]);
        assert_eq!(parse_line(&assistant(r#""plain string""#, "null")), vec![]);
        assert_eq!(parse_line(r#"{"type":"assistant","session_id":"s1"}"#), vec![]);
        assert_eq!(parse_line(r#"{"type":"assistant","message":null}"#), vec![]);
    }

    #[test]
    fn tool_summaries() {
        assert_eq!(tool_use("Read", r#"{"file_path":"/p/a.php","limit":50}"#), tool("Read", "/p/a.php"));
        assert_eq!(
            tool_use("Edit", r#"{"file_path":"/p/b.vue","old_string":"a","new_string":"b"}"#),
            edited("Edit", "/p/b.vue", (1, 1))
        );
        assert_eq!(tool_use("Write", r#"{"file_path":"/p/c.md","content":"x"}"#), edited("Write", "/p/c.md", (1, 0)));
        assert_eq!(tool_use("NotebookEdit", r#"{"notebook_path":"/p/n.ipynb"}"#), tool("NotebookEdit", "/p/n.ipynb"));
        assert_eq!(tool_use("Bash", r#"{"command":"php artisan test"}"#), tool("Bash", "php artisan test"));
        let input = "mcp__tandom__terminal_input";
        assert_eq!(tool_use(input, r#"{"tab":"dev","text":"y"}"#), tool(input, "y"));
        assert_eq!(tool_use(input, r#"{"tab":"dev","text":"y","keys":["down","enter"]}"#), tool(input, "y [down] [enter]"));
        assert_eq!(tool_use("mcp__tandom__editor_open", r#"{"path":"src/a.rs","line":3}"#), tool("mcp__tandom__editor_open", "src/a.rs"));
        assert_eq!(tool_use("Grep", r#"{"pattern":"fn \\w+\\(","path":"src"}"#), tool("Grep", r"fn \w+\("));
        assert_eq!(tool_use("Glob", r#"{"pattern":"**/*.vue"}"#), tool("Glob", "**/*.vue"));
        assert_eq!(
            tool_use("Task", r#"{"description":"Find the login form","prompt":"...","subagent_type":"Explore"}"#),
            tool("Task", "Find the login form")
        );
        assert_eq!(tool_use("Agent", r#"{"description":"Review the diff","prompt":"..."}"#), tool("Agent", "Review the diff"));
        // tools without a rule, and inputs that are not what we expect
        assert_eq!(tool_use("WebFetch", r#"{"url":"https://example.com"}"#), tool("WebFetch", ""));
        assert_eq!(tool_use("mcp__jira__get_issue", r#"{"key":"LOGIN-42"}"#), tool("mcp__jira__get_issue", ""));
        assert_eq!(tool_use("Read", r#"{}"#), tool("Read", ""));
        assert_eq!(tool_use("Read", r#"{"file_path":12}"#), tool("Read", ""));
        assert_eq!(tool_use("Bash", "null"), tool("Bash", ""));
        assert_eq!(tool_use("Bash", r#""ls""#), tool("Bash", ""));
        // no name and no input at all
        let line = assistant(r#"[{"type":"tool_use","id":"toolu_01"}]"#, "null");
        assert_eq!(parse_line(&line), tool("", ""));
    }

    #[test]
    fn bash_summary_is_one_short_line() {
        let long = "x".repeat(200);
        let ClaudeEvent::ToolUse { summary, .. } = &tool_use("Bash", &format!(r#"{{"command":"{long}"}}"#))[0] else {
            panic!("no tool use");
        };
        assert_eq!(summary.chars().count(), 81);
        assert_eq!(*summary, format!("{}…", "x".repeat(80)));

        // exactly 80 characters is not cut
        let exact = "y".repeat(80);
        assert_eq!(tool_use("Bash", &format!(r#"{{"command":"{exact}"}}"#)), tool("Bash", &exact));

        // newlines and runs of spaces become one space
        assert_eq!(
            tool_use("Bash", r#"{"command":"cd backend &&\n  composer install\t--no-dev\n"}"#),
            tool("Bash", "cd backend && composer install --no-dev")
        );

        // cut on characters, not bytes
        let unicode = "é😀".repeat(50);
        let ClaudeEvent::ToolUse { summary, .. } = &tool_use("Bash", &format!(r#"{{"command":"{unicode}"}}"#))[0] else {
            panic!("no tool use");
        };
        assert_eq!(*summary, format!("{}…", "é😀".repeat(40)));
    }

    #[test]
    fn a_long_file_path_is_not_cut() {
        let path = format!("/Users/t/projects/acme/LOGIN-42/backend/{}/LoginController.php", "app/Http/Controllers".repeat(3));
        assert!(path.chars().count() > SUMMARY_CHARS);
        assert_eq!(tool_use("Edit", &format!(r#"{{"file_path":"{path}","old_string":"a","new_string":"b"}}"#)), edited("Edit", &path, (1, 1)));
    }

    // The lines of a real CLI (v2.1.332, 2026-12-20), shortened.
    #[test]
    fn task_list_calls_give_todo_steps() {
        use crate::todos::{TodoStatus, TodoStep};
        let create = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_013","name":"TaskCreate","input":{"subject":"Alpha step","description":"Alpha step","activeForm":"Running Alpha step"},"caller":{"type":"direct"}}]},"parent_tool_use_id":null}"#;
        let events = parse_line(create);
        assert!(matches!(&events[0], ClaudeEvent::ToolUse { name, .. } if name == "TaskCreate"));
        assert_eq!(events[1], ClaudeEvent::Todo(TodoStep::Create { call: "toolu_013".into(), text: "Alpha step".into(), active: Some("Running Alpha step".into()) }));

        let created = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_013","type":"tool_result","content":"Task #1 created successfully: Alpha step"}]},"parent_tool_use_id":null,"tool_use_result":{"task":{"id":"1","subject":"Alpha step","description":"Alpha step"}}}"#;
        assert_eq!(
            parse_line(created),
            vec![
                ClaudeEvent::ToolResult { ok: true, server_url: None, reason: None, output: Some("Task #1 created successfully: Alpha step".into()), id: Some("toolu_013".into()) },
                ClaudeEvent::Todo(TodoStep::Created { call: "toolu_013".into(), id: "1".into(), text: Some("Alpha step".into()) }),
            ]
        );

        let update = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_01L","name":"TaskUpdate","input":{"taskId":"1","status":"in_progress"}}]},"parent_tool_use_id":null}"#;
        let step = TodoStep::Update { id: "1".into(), status: Some(TodoStatus::InProgress), text: None, active: None, deleted: false };
        assert_eq!(parse_line(update).get(1), Some(&ClaudeEvent::Todo(step)));
        // its result says nothing new
        let updated = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_01L","type":"tool_result","content":"Updated task #1 status"}]},"parent_tool_use_id":null,"tool_use_result":{"success":true,"taskId":"1","updatedFields":["status"],"statusChange":{"from":"pending","to":"in_progress"}}}"#;
        assert_eq!(parse_line(updated).len(), 1);
        // the list of a subagent is its own
        let theirs = create.replace(r#""parent_tool_use_id":null"#, r#""parent_tool_use_id":"toolu_parent""#);
        assert!(!parse_line(&theirs).iter().any(|event| matches!(event, ClaudeEvent::Todo(_))));
        let theirs = created.replace(r#""parent_tool_use_id":null"#, r#""parent_tool_use_id":"toolu_parent""#);
        assert!(!parse_line(&theirs).iter().any(|event| matches!(event, ClaudeEvent::Todo(_))));
    }

    #[test]
    fn tool_result_gives_tool_result() {
        let ok = user(r#"[{"tool_use_id":"toolu_01","type":"tool_result","content":"{\n  \"name\": \"acme/backend\"\n}"}]"#);
        assert_eq!(parse_line(&ok), vec![result(true, "{\n  \"name\": \"acme/backend\"\n}", "toolu_01")]);

        let explicit = user(r#"[{"tool_use_id":"toolu_01","type":"tool_result","content":[{"type":"text","text":"done"}],"is_error":false}]"#);
        assert_eq!(parse_line(&explicit), vec![result(true, "done", "toolu_01")]);

        let denied = user(
            r#"[{"type":"tool_result","content":"Claude requested permissions to use Bash, but you haven't granted it yet.","is_error":true,"tool_use_id":"toolu_02"}]"#,
        );
        assert_eq!(
            parse_line(&denied),
            vec![ClaudeEvent::ToolResult {
                ok: false,
                server_url: None,
                reason: Some("Claude requested permissions to use Bash, but you haven't granted it yet.".into()),
                output: Some("Claude requested permissions to use Bash, but you haven't granted it yet.".into()),
                id: Some("toolu_02".into()),
            }]
        );

        let two = user(
            r#"[{"type":"tool_result","tool_use_id":"a","content":"x"},{"type":"text","text":"note"},{"type":"tool_result","tool_use_id":"b","content":"y","is_error":true}]"#,
        );
        assert_eq!(
            parse_line(&two),
            vec![
                result(true, "x", "a"),
                result(false, "y", "b"),
            ]
        );
    }

    #[test]
    fn tool_result_reason_is_cut_to_one_line() {
        let long = "x".repeat(120);
        let line = user(&format!(r#"[{{"type":"tool_result","tool_use_id":"t","content":"{long}\nmore","is_error":true}}]"#));
        let ClaudeEvent::ToolResult { reason: Some(reason), .. } = &parse_line(&line)[0] else {
            panic!("expected a reason");
        };
        assert_eq!(*reason, one_line(&format!("{long}\nmore"), SUMMARY_CHARS));
        assert!(reason.ends_with('…'));

        // whitespace-only content gives no reason, not an empty one
        let blank = user(r#"[{"type":"tool_result","tool_use_id":"t","content":"   ","is_error":true}]"#);
        assert_eq!(parse_line(&blank), vec![ClaudeEvent::ToolResult { ok: false, server_url: None, reason: None, output: None, id: Some("t".into()) }]);
    }

    #[test]
    fn tool_result_names_the_server_its_output_announces() {
        let vite = user(
            r#"[{"tool_use_id":"t","type":"tool_result","content":"  VITE v5.0.0  ready in 300 ms\n\n  ➜  Local:   http://localhost:5173/\n"}]"#,
        );
        let url = Some("http://localhost:5173/".to_string());
        assert_eq!(parse_line(&vite), vec![ClaudeEvent::ToolResult { ok: true, server_url: url.clone(), reason: None, output: Some("  VITE v5.0.0  ready in 300 ms\n\n  ➜  Local:   http://localhost:5173/".into()), id: Some("t".into()) }]);

        let in_parts = user(
            r#"[{"tool_use_id":"t","type":"tool_result","content":[{"type":"text","text":"<stdout>\n  ➜  Local:   http://localhost:5173/\n</stdout>"}]}]"#,
        );
        assert_eq!(parse_line(&in_parts), vec![ClaudeEvent::ToolResult { ok: true, server_url: url, reason: None, output: Some("<stdout>\n  ➜  Local:   http://localhost:5173/\n</stdout>".into()), id: Some("t".into()) }]);
    }

    #[test]
    fn user_lines_without_tool_results_give_nothing() {
        // a replayed prompt, and a subagent's prompt
        assert_eq!(parse_line(&user(r#""What does the auth module do?""#)), vec![]);
        assert_eq!(parse_line(&user(r#"[{"type":"text","text":"Find the login form"}]"#)), vec![]);
        assert_eq!(parse_line(r#"{"type":"user"}"#), vec![]);
    }

    #[test]
    fn subagent_text_is_dropped_but_tools_are_kept() {
        let text = assistant(r#"[{"type":"text","text":"Searching..."}]"#, r#""toolu_parent""#);
        assert_eq!(parse_line(&text), vec![]);

        let tools = assistant(r#"[{"type":"tool_use","id":"t","name":"Grep","input":{"pattern":"login"}}]"#, r#""toolu_parent""#);
        // a subagent's call names the call that started it
        assert_eq!(
            parse_line(&tools),
            vec![ClaudeEvent::ToolUse { name: "Grep".into(), summary: "login".into(), id: Some("t".into()), parent: Some("toolu_parent".into()), lines: None, detail: Some("pattern: login".into()) }]
        );

        let streamed = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"sub"}},"session_id":"s1","parent_tool_use_id":"toolu_parent"}"#;
        assert_eq!(parse_line(streamed), vec![]);

        let result = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"3 files"}]},"parent_tool_use_id":"toolu_parent","session_id":"s1"}"#;
        assert_eq!(parse_line(result), vec![self::result(true, "3 files", "t")]);
    }

    fn ended(task_id: &str, outcome: AgentOutcome, exit_code: Option<i64>, report: Option<&str>, file: &str) -> ClaudeEvent {
        ClaudeEvent::AgentEnded { task_id: task_id.into(), outcome, exit_code, report: report.map(String::from), output_file: Some(file.into()) }
    }

    #[test]
    fn subagent_tasks() {
        // as the CLI (v2.1.332) printed them for a background subagent, on 2026-12-18
        let started = r#"{"type":"system","subtype":"task_started","task_id":"a41a689d456e78724","run_id":"0mxtbqzf9-b2b870df","tool_use_id":"toolu_01KN","description":"Sleep 4 seconds background","subagent_type":"general-purpose","is_backgrounded":true,"spawn_depth":1,"task_type":"local_agent","prompt":"Run `sleep 4`","uuid":"e6fe","session_id":"s1"}"#;
        assert_eq!(
            parse_line(started),
            vec![ClaudeEvent::AgentStarted {
                task_id: "a41a689d456e78724".into(),
                description: "Sleep 4 seconds background".into(),
                kind: Some("general-purpose".into()),
                background: true,
                tool_use_id: Some("toolu_01KN".into()),
            }]
        );
        let progress = r#"{"type":"system","subtype":"task_progress","task_id":"a41a689d456e78724","tool_use_id":"toolu_01KN","description":"Running Pause for 4 seconds","subagent_type":"general-purpose","usage":{"total_tokens":16518,"tool_uses":1,"duration_ms":992},"last_tool_name":"Bash","session_id":"s1"}"#;
        assert_eq!(
            parse_line(progress),
            vec![ClaudeEvent::AgentProgress {
                task_id: "a41a689d456e78724".into(),
                activity: Some("Pause for 4 seconds".into()),
                tool_uses: Some(1),
                tokens: Some(16518),
            }]
        );
        let done = r#"{"type":"system","subtype":"task_notification","task_id":"a41a689d456e78724","tool_use_id":"toolu_01KN","status":"completed","output_file":"/tmp/x.output","summary":"done","summary_is_report":true,"usage":{"total_tokens":22711,"tool_uses":1,"duration_ms":5910},"session_id":"s1"}"#;
        assert_eq!(
            parse_line(done),
            vec![ended("a41a689d456e78724", AgentOutcome::Completed, None, Some("done"), "/tmp/x.output")]
        );
        // a summary that is no report only says how it ended
        let bare = done.replace(r#""summary_is_report":true"#, r#""summary_is_report":false"#);
        assert_eq!(parse_line(&bare), vec![ended("a41a689d456e78724", AgentOutcome::Completed, None, None, "/tmp/x.output")]);
        let failed = done.replace(r#""status":"completed""#, r#""status":"failed""#);
        assert_eq!(parse_line(&failed), vec![ended("a41a689d456e78724", AgentOutcome::Failed, None, Some("done"), "/tmp/x.output")]);

        // a shell a subagent runs is a task too, but not an agent, nor a command of the session
        let shell = r#"{"type":"system","subtype":"task_started","task_id":"bdufvaf05","owned_by_subagent":true,"tool_use_id":"toolu_012R","description":"Pause for 4 seconds","is_backgrounded":false,"parent_task_id":"a5ac1d89210f47e3f","task_type":"local_bash","session_id":"s1"}"#;
        assert_eq!(parse_line(shell), vec![]);
        // and lines the panel has no use for give nothing
        assert_eq!(parse_line(r#"{"type":"system","subtype":"task_updated","task_id":"a","patch":{"status":"completed"}}"#), vec![]);
        assert_eq!(parse_line(r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#), vec![ClaudeEvent::BackgroundTasks(0)]);
        assert_eq!(
            parse_line(r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"a1","task_type":"local_agent"},{"task_id":"b1","task_type":"local_bash"}]}"#),
            vec![ClaudeEvent::BackgroundTasks(2)]
        );
        assert_eq!(parse_line(r#"{"type":"system","subtype":"task_started","task_type":"local_agent"}"#), vec![]);
    }

    #[test]
    fn background_command_tasks() {
        // as the CLI printed them for `Bash` with `run_in_background`, on 2026-12-18
        let started = r#"{"type":"system","subtype":"task_started","task_id":"bqaq1l7ht","run_id":"0mxtcqt5q-6f678d99","tool_use_id":"toolu_011X","description":"Background sleep then echo done","is_backgrounded":true,"task_type":"local_bash","uuid":"8609","session_id":"s1"}"#;
        assert_eq!(
            parse_line(started),
            vec![ClaudeEvent::CommandStarted {
                task_id: "bqaq1l7ht".into(),
                description: "Background sleep then echo done".into(),
                tool_use_id: Some("toolu_011X".into()),
            }]
        );
        let done = r#"{"type":"system","subtype":"task_notification","task_id":"bqaq1l7ht","run_id":"0mxtcqt5q-6f678d99","tool_use_id":"toolu_011X","status":"completed","output_file":"/tmp/b.output","summary":"Background command \"Background sleep then echo done\" completed (exit code 0)","uuid":"1f67","session_id":"s1"}"#;
        assert_eq!(parse_line(done), vec![ended("bqaq1l7ht", AgentOutcome::Completed, Some(0), None, "/tmp/b.output")]);
        let failed = done.replace("(exit code 0)", "(exit code 101)");
        assert_eq!(parse_line(&failed), vec![ended("bqaq1l7ht", AgentOutcome::Failed, Some(101), None, "/tmp/b.output")]);
        // a long command in the foreground is a task as well, but its tool row shows it
        let foreground = started.replace(r#""is_backgrounded":true"#, r#""is_backgrounded":false"#);
        assert_eq!(parse_line(&foreground), vec![]);
        // and so is a background shell of a subagent
        let of_subagent = started.replace(r#""task_type""#, r#""owned_by_subagent":true,"task_type""#);
        assert_eq!(parse_line(&of_subagent), vec![]);
    }

    #[test]
    fn result_gives_done() {
        let ok = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":5321,"duration_api_ms":4870,"num_turns":3,"result":"The backend is on Laravel 11.","session_id":"s1","total_cost_usd":0.0123,"usage":{"input_tokens":12,"output_tokens":80},"permission_denials":[],"uuid":"u9"}"#;
        assert_eq!(parse_line(ok), vec![ClaudeEvent::Done { ok: true, cost_usd: Some(0.0123), denied_tools: Vec::new() }]);

        // an integer cost, no cost, a cost of the wrong type
        assert_eq!(
            parse_line(r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0}"#),
            vec![ClaudeEvent::Done { ok: true, cost_usd: Some(0.0), denied_tools: Vec::new() }]
        );
        assert_eq!(
            parse_line(r#"{"type":"result","subtype":"success","is_error":false}"#),
            vec![ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() }]
        );
        assert_eq!(
            parse_line(r#"{"type":"result","subtype":"success","total_cost_usd":"free"}"#),
            vec![ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() }]
        );
        // nothing but the type: no sign of an error
        assert_eq!(parse_line(r#"{"type":"result"}"#), vec![ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() }]);
    }

    #[test]
    fn error_result_gives_error_then_done() {
        let login = r#"{"type":"result","subtype":"success","is_error":true,"duration_ms":40,"num_turns":1,"result":"Invalid API key · Please run /login","session_id":"s1","total_cost_usd":0}"#;
        assert_eq!(
            parse_line(login),
            vec![
                ClaudeEvent::Error("Invalid API key · Please run /login".into()),
                ClaudeEvent::Done { ok: false, cost_usd: Some(0.0), denied_tools: Vec::new() }
            ]
        );

        let errors = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Request was aborted.","second"],"session_id":"s1","total_cost_usd":0.004}"#;
        assert_eq!(
            parse_line(errors),
            vec![
                ClaudeEvent::Error("Request was aborted.\nsecond".into()),
                ClaudeEvent::Done { ok: false, cost_usd: Some(0.004), denied_tools: Vec::new() }
            ]
        );

        // no is_error: the subtype decides
        let max_turns = r#"{"type":"result","subtype":"error_max_turns","num_turns":25,"session_id":"s1","total_cost_usd":1.5}"#;
        assert_eq!(
            parse_line(max_turns),
            vec![
                ClaudeEvent::Error("Claude stopped: the turn limit was reached".into()),
                ClaudeEvent::Done { ok: false, cost_usd: Some(1.5), denied_tools: Vec::new() }
            ]
        );
        assert_eq!(
            parse_line(r#"{"type":"result","subtype":"error_new_kind"}"#),
            vec![
                ClaudeEvent::Error("Claude stopped with an error (error_new_kind)".into()),
                ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() }
            ]
        );
        assert_eq!(
            parse_line(r#"{"type":"result","is_error":true,"result":"  "}"#),
            vec![ClaudeEvent::Error("Claude stopped with an error".into()), ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() }]
        );
    }

    #[test]
    fn error_lines_give_error() {
        for (line, message) in [
            (r#"{"type":"error","error":{"type":"invalid_request_error","message":"Prompt is too long"}}"#, "Prompt is too long"),
            (r#"{"type":"error","error":"Session not found"}"#, "Session not found"),
            (r#"{"type":"error","message":" No conversation found "}"#, "No conversation found"),
            (r#"{"type":"error"}"#, "Claude reported an error"),
            (r#"{"type":"error","error":{"message":""}}"#, "Claude reported an error"),
        ] {
            assert_eq!(parse_line(line), vec![ClaudeEvent::Error(message.into())], "{line}");
        }
    }

    #[test]
    fn malformed_lines_give_nothing() {
        let deep = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
        for line in [
            "",
            "   ",
            "\n",
            "not json",
            "Waiting for background work to finish",
            "{",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"cut off"#,
            r#"{"type":"result"}{"type":"result"}"#,
            "null",
            "true",
            "42",
            r#""result""#,
            "[]",
            r#"[{"type":"result"}]"#,
            "{}",
            r#"{"type":null}"#,
            r#"{"type":7}"#,
            r#"{"type":["result"]}"#,
            r#"{"TYPE":"result"}"#,
            "\u{feff}{\"type\":\"result\"}",
            deep.as_str(),
        ] {
            assert_eq!(parse_line(line), vec![], "{}", line.chars().take(60).collect::<String>());
        }
    }

    #[test]
    fn unknown_types_give_nothing() {
        for line in [
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"ws-interrupt-1","response":{"still_queued":[]}}}"#,
            // a control_request subtype other than can_use_tool (this app only ever sends
            // "interrupt" ones; receiving one back would be unexpected, but still ignored)
            r#"{"type":"control_request","request_id":"r1","request":{"subtype":"interrupt"}}"#,
            r#"{"type":"control_request","request_id":"r1","request":{}}"#,
            r#"{"type":"control_request"}"#,
            r#"{"type":"prompt_suggestion","suggestion":"run the tests"}"#,
            r#"{"type":"tool_progress","tool_use_id":"t","elapsed_time_seconds":3}"#,
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#,
            r#"{"type":"something_new","text":"hello"}"#,
            r#"{"type":""}"#,
        ] {
            assert_eq!(parse_line(line), vec![], "{line}");
        }
    }

    #[test]
    fn assistant_usage_gives_context_used() {
        // as the CLI (v2.1.332) prints it: cache reads and writes count, subagents do not
        let usage = r#""usage":{"input_tokens":2,"cache_creation_input_tokens":7114,"cache_read_input_tokens":15493,"output_tokens":4,"service_tier":"standard"}"#;
        let main = format!(
            r#"{{"type":"assistant","message":{{"id":"msg_1","model":"claude-haiku-5-5","role":"assistant","content":[{{"type":"text","text":"Hi"}}],{usage}}},"parent_tool_use_id":null}}"#
        );
        let cost = ClaudeEvent::Usage { message_id: Some("msg_1".into()), input: 22_609, output: 4 };
        assert_eq!(
            parse_line(&main),
            vec![
                ClaudeEvent::Text("Hi".into()),
                cost.clone(),
                ClaudeEvent::ContextUsed { model: Some("claude-haiku-5-5".into()), tokens: 22_613 },
            ]
        );
        // a subagent's message costs tokens too, but is not in the conversation's context
        let sub = main.replace(r#""parent_tool_use_id":null"#, r#""parent_tool_use_id":"toolu_1""#);
        assert_eq!(parse_line(&sub), vec![cost]);
        // no usage, an empty one, or one of the wrong type: nothing
        for usage in [r#""usage":{}"#, r#""usage":{"input_tokens":0}"#, r#""usage":{"input_tokens":"many"}"#, r#""usage":null"#] {
            let line = format!(r#"{{"type":"assistant","message":{{"content":[],{usage}}},"parent_tool_use_id":null}}"#);
            assert_eq!(parse_line(&line), vec![], "{usage}");
        }
        let no_model = r#"{"type":"assistant","message":{"content":[],"usage":{"input_tokens":10}},"parent_tool_use_id":null}"#;
        assert_eq!(
            parse_line(no_model),
            vec![
                ClaudeEvent::Usage { message_id: None, input: 10, output: 0 },
                ClaudeEvent::ContextUsed { model: None, tokens: 10 },
            ]
        );
    }

    #[test]
    fn result_model_usage_gives_context_windows() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.0017,"modelUsage":{"claude-haiku-5-5":{"inputTokens":1174,"contextWindow":1000000,"maxOutputTokens":128000},"claude-opus-5-5":{"contextWindow":0},"odd":{"contextWindow":"big"},"none":7}}"#;
        assert_eq!(
            parse_line(line),
            vec![
                ClaudeEvent::ContextWindow { model: "claude-haiku-5-5".into(), tokens: 1_000_000 },
                ClaudeEvent::Done { ok: true, cost_usd: Some(0.0017), denied_tools: Vec::new() },
            ]
        );
    }

    #[test]
    fn rate_limit_event_gives_windows() {
        // as the CLI (v2.1.332) prints it
        let line = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1797542400,"rateLimitType":"five_hour","utilization":0.9,"overageStatus":"rejected","isUsingOverage":false,"surpassedThreshold":0.9,"unifiedWindows":{"seven_day":{"utilization":0.7,"resetsAt":1797868800,"status":"allowed"},"five_hour":{"utilization":0.9,"resetsAt":1797542400,"status":"allowed_warning","surpassedThreshold":0.9}},"overageEnabled":false},"session_id":"s1"}"#;
        assert_eq!(
            parse_line(line),
            vec![ClaudeEvent::RateLimits(vec![
                RateWindow { kind: "five_hour".into(), utilization: Some(0.9), resets_at: Some(1_797_542_400), status: Some("allowed_warning".into()) },
                RateWindow { kind: "seven_day".into(), utilization: Some(0.7), resets_at: Some(1_797_868_800), status: Some("allowed".into()) },
            ])]
        );
        // without unifiedWindows: the window at the top level
        let single = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"seven_day_opus","utilization":1.4,"resetsAt":1797868800}}"#;
        assert_eq!(
            parse_line(single),
            vec![ClaudeEvent::RateLimits(vec![RateWindow {
                kind: "seven_day_opus".into(),
                utilization: Some(1.0),
                resets_at: Some(1_797_868_800),
                status: Some("rejected".into()),
            }])]
        );
        // nothing to show
        for line in [
            r#"{"type":"rate_limit_event"}"#,
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}"#,
            r#"{"type":"rate_limit_event","rate_limit_info":{"unifiedWindows":{"five_hour":{"status":"allowed"},"x":3}}}"#,
            r#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","utilization":"lots"}}"#,
        ] {
            assert_eq!(parse_line(line), vec![], "{line}");
        }
    }

    #[test]
    fn unicode_survives() {
        // raw UTF-8, \u escapes, a surrogate pair, and escaped control characters
        assert_eq!(
            parse_line(&delta(r#""héllo — 日本語 👍 \u00e9 \ud83d\ude00 \"q\" \\ \n\t""#)),
            vec![ClaudeEvent::TextDelta("héllo — 日本語 👍 é 😀 \"q\" \\ \n\t".into())]
        );
        let text = assistant(r#"[{"type":"text","text":"Klaar ✅ — zie `größe.php`\nعربى"}]"#, "null");
        assert_eq!(parse_line(&text), vec![ClaudeEvent::Text("Klaar ✅ — zie `größe.php`\nعربى".into())]);
        assert_eq!(
            tool_use("Read", r#"{"file_path":"/Users/t/Projecten/café/naïve file.php"}"#),
            tool("Read", "/Users/t/Projecten/café/naïve file.php")
        );
        // a lone surrogate is invalid JSON for serde: no events, no panic
        assert_eq!(parse_line(&delta(r#""\ud83d""#)), vec![]);
    }

    #[test]
    fn surrounding_whitespace_is_ignored() {
        let line = format!("  {INIT}\r\n");
        assert!(matches!(parse_line(&line)[..], [ClaudeEvent::SessionStarted { .. }, ClaudeEvent::Commands(_), ClaudeEvent::TurnBegan]));
    }

    // -- command line and stdin lines ----------------------------------------------------------

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    /// Of a session without rules.
    const SETTINGS: &str = r#"{"attribution":{"commit":"","pr":""}}"#;
    const BASE_ARGS: [&str; 13] = [
        "-p",
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-mode",
        "acceptEdits",
        "--permission-prompt-tool",
        "stdio",
        "--settings",
        SETTINGS,
    ];

    #[test]
    fn permission_modes_are_checked() {
        assert_eq!(permission_mode_arg(None), "acceptEdits");
        assert_eq!(permission_mode_arg(Some("")), "acceptEdits");
        assert_eq!(permission_mode_arg(Some("plan")), "plan");
        assert_eq!(permission_mode_arg(Some(" manual ")), "manual");
        assert_eq!(permission_mode_arg(Some("default")), "manual");
        assert_eq!(permission_mode_arg(Some("auto")), "auto");
        assert_eq!(permission_mode_arg(Some("bypassPermissions")), FULL_ACCESS_MODE);
        // not offered by this app: never passed on
        assert_eq!(permission_mode_arg(Some("dontAsk")), "acceptEdits");
        assert_eq!(permission_mode_arg(Some("BypassPermissions")), "acceptEdits");
        assert_eq!(permission_mode_arg(Some("--dangerously-skip-permissions")), "acceptEdits");
        let launch = |model: Option<&str>, mode: &str| Launch {
            model: model.map(String::from),
            permission_mode: Some(mode.into()),
            ..Launch::default()
        };
        let args = strings(&build_args_with(&launch(Some("opus"), "plan"), None, &[], None, &[], None, &Rules::default()));
        assert_eq!(args[7..], ["--permission-mode", "plan", "--permission-prompt-tool", "stdio", "--settings", SETTINGS, "--model", "opus"]);
        let args = strings(&build_args_with(&launch(None, "bypassPermissions"), None, &[], None, &[], None, &Rules::default()));
        assert_eq!(args[7..], ["--permission-mode", "bypassPermissions", "--permission-prompt-tool", "stdio", "--settings", SETTINGS]);
        assert!(!args.iter().any(|a| a.contains("dangerously")), "{args:?}");
        assert_eq!(strings(&build_args_with(&launch(None, "nonsense"), None, &[], None, &[], None, &Rules::default())), BASE_ARGS);
    }

    #[test]
    fn efforts_are_checked() {
        assert_eq!(EFFORTS, ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(effort_arg(None), None);
        assert_eq!(effort_arg(Some("")), None);
        assert_eq!(effort_arg(Some(" high ")), Some("high"));
        assert_eq!(effort_arg(Some("XHigh")), Some("xhigh"));
        assert_eq!(effort_arg(Some("bogus")), None);
        assert_eq!(effort_arg(Some("--model")), None);
        let with = |effort: &str| Launch { effort: Some(effort.into()), ..Launch::default() };
        let args = strings(&build_args_with(&with("max"), Some("abc"), &[PathBuf::from("/p/b")], None, &[], None, &Rules::default()));
        assert_eq!(args[..13], BASE_ARGS);
        assert_eq!(args[13..], ["--effort", "max", "--resume", "abc", "--add-dir", "/p/b"]);
        let both = Launch { model: Some("opus".into()), effort: Some("low".into()), ..Launch::default() };
        assert_eq!(strings(&build_args_with(&both, None, &[], None, &[], None, &Rules::default()))[13..], ["--model", "opus", "--effort", "low"]);
        assert_eq!(strings(&build_args_with(&with("extreme"), None, &[], None, &[], None, &Rules::default())), BASE_ARGS);
    }

    #[test]
    fn system_prompt_addition_is_appended() {
        let args = strings(&build_args_with(&Launch::default(), None, &[], Some("  Always use tabs.  "), &[], None, &Rules::default()));
        assert_eq!(args[13..], ["--append-system-prompt", "Always use tabs."]);
        assert_eq!(strings(&build_args_with(&Launch::default(), None, &[], Some("   "), &[], None, &Rules::default())), BASE_ARGS, "blank adds nothing");
        assert_eq!(strings(&build_args_with(&Launch::default(), None, &[], None, &[], None, &Rules::default())), BASE_ARGS);
    }

    #[test]
    fn what_is_off_is_denied_beside_the_browser_s_files() {
        let off = Rules { deny: vec!["Agent(tester)".into(), "Skill(security)".into()], ..Default::default() };
        let args = strings(&build_args_with(&Launch::default(), None, &[], None, &[], None, &off));
        assert_eq!(args[13..], ["--disallowedTools", "Agent(tester),Skill(security)"]);
        let own = McpServerConfig { name: crate::app_tools::SERVER_NAME.into(), enabled: true, ..Default::default() };
        let args = strings(&build_args_with(&Launch::default(), None, &[], None, &[own], None, &off));
        assert_eq!(args.iter().filter(|arg| *arg == "--disallowedTools").count(), 1);
        assert!(args.iter().any(|arg| arg.starts_with("Agent(tester),Skill(security),Read(")));
    }

    #[test]
    fn what_is_always_allowed_goes_along_as_settings() {
        let rules = Rules { allow: vec!["Bash(php -v)".into()], ..Default::default() };
        let args = strings(&build_args_with(&Launch::default(), None, &[], None, &[], None, &rules));
        assert_eq!(args[11], "--settings");
        assert_eq!(serde_json::from_str::<Value>(&args[12]).unwrap()["permissions"]["allow"], json!(["Bash(php -v)"]));
        let line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"php -v"},"permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"php -v"}],"behavior":"allow","destination":"localSettings"}]}}"#;
        let Some(ClaudeEvent::PermissionRequest { always, input, .. }) = parse_line(line).pop() else { panic!() };
        assert_eq!(always, rules.allow);
        let answer: Value = serde_json::from_str(&permission_response_line("r1", true, &input, &always)).unwrap();
        let updated = &answer["response"]["response"]["updatedPermissions"][0];
        assert_eq!((&updated["destination"], &updated["rules"][0]["ruleContent"]), (&json!("session"), &json!("php -v")));
    }

    #[test]
    fn mcp_servers_become_mcp_config() {
        let server = McpServerConfig {
            name: "docs".into(),
            command: "npx".into(),
            args: vec!["-y".into(), "docs-mcp".into()],
            env: BTreeMap::from([("API_KEY".to_string(), "x".to_string())]),
            enabled: true,
        };
        let file = McpConfigFile::write(std::slice::from_ref(&server)).unwrap().unwrap();
        let path = file.path.clone();
        // the system cleared the temp folder
        std::fs::remove_file(&path).unwrap();
        file.ensure("{}").unwrap();
        // and another permission mode was chosen
        file.ensure(&mcp_config_json(std::slice::from_ref(&server)).unwrap()).unwrap();
        let args = strings(&build_args_with(&Launch::default(), None, &[], None, std::slice::from_ref(&server), Some(&path), &Rules::default()));
        assert_eq!(args[13..], ["--mcp-config".to_string(), path.display().to_string()], "nothing of the servers is in the arguments");
        let config: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["docs"]["command"], "npx");
        assert_eq!(config["mcpServers"]["docs"]["args"], json!(["-y", "docs-mcp"]));
        assert_eq!(config["mcpServers"]["docs"]["env"]["API_KEY"], "x");
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        drop(file);
        assert!(!path.exists(), "the file goes with the session");

        // a disabled server is left out entirely, and the flag disappears with it
        let disabled = McpServerConfig { enabled: false, ..server };
        assert!(McpConfigFile::write(&[disabled]).unwrap().is_none());
    }

    #[test]
    fn the_mode_counts_for_tandoms_own_tools() {
        use crate::app_tools::{Access, SERVER_NAME};
        let own = McpServerConfig { name: SERVER_NAME.into(), enabled: true, ..Default::default() };
        let allowed = |mode: &str| {
            let launch = Launch { permission_mode: Some(mode.into()), ..Launch::default() };
            let args = strings(&build_args_with(&launch, None, &[], None, std::slice::from_ref(&own), None, &Rules::default()));
            let at = args.iter().position(|arg| arg == "--allowedTools").unwrap();
            args[at + 1].split(',').map(String::from).collect::<Vec<_>>()
        };
        for mode in PERMISSION_MODES {
            let has = |tool: &str| allowed(mode).contains(&format!("mcp__tandom__{tool}"));
            assert!(has("files_list") && has("browser_snapshot") && !has("terminal_run"), "{mode}");
            let acts = ["acceptEdits", FULL_ACCESS_MODE].contains(mode);
            assert_eq!([has("browser_click"), has("editor_open"), has("worktree_open")], [acts; 3], "{mode}");
            assert_eq!(own_tools_access(mode) == Access::Look, *mode == "plan", "{mode}");
        }
    }

    #[test]
    fn news_of_a_background_task_is_not_a_running_turn() {
        assert!(is_turn_output(&ClaudeEvent::TurnBegan));
        assert!(is_turn_output(&ClaudeEvent::TextDelta("a".into())));
        let call = |parent: Option<&str>| ClaudeEvent::ToolUse {
            name: "Bash".into(),
            summary: String::new(),
            id: None,
            parent: parent.map(String::from),
            lines: None,
            detail: None,
        };
        assert!(is_turn_output(&call(None)));
        assert!(!is_turn_output(&call(Some("agent"))));
        assert!(!is_turn_output(&ClaudeEvent::BackgroundTasks(1)));
        assert!(!is_turn_output(&ClaudeEvent::AgentProgress { task_id: "t".into(), activity: None, tool_uses: None, tokens: None }));
    }

    #[test]
    fn login_takes_the_api_key_out_of_the_environment() {
        assert_eq!(env_to_remove(ClaudeConnection::Login), ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]);
        assert!(env_to_remove(ClaudeConnection::ApiKeyEnv).is_empty());
        // the default options use the login
        assert_eq!(ClaudeOptions::default().connection, ClaudeConnection::Login);
    }

    #[test]
    fn result_lists_denied_tools() {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.5,"permission_denials":[{"tool_name":"Bash","tool_use_id":"a","tool_input":{}},{"tool_name":"WebFetch"},{"tool_name":"Bash"},{}]}"#;
        assert_eq!(
            parse_line(line),
            vec![ClaudeEvent::Done {
                ok: true,
                cost_usd: Some(0.5),
                denied_tools: vec!["Bash".into(), "WebFetch".into(), "a tool".into()]
            }]
        );
        let odd = r#"{"type":"result","permission_denials":"nope"}"#;
        assert_eq!(parse_line(odd), vec![ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() }]);
    }

    #[test]
    fn args_for_a_new_session() {
        assert_eq!(strings(&build_args(None, None, &[])), BASE_ARGS);
        assert_eq!(strings(&build_args(None, Some(""), &[])), BASE_ARGS);
    }

    #[test]
    fn args_with_resume_and_dirs() {
        let dirs = [PathBuf::from("/p/acme/LOGIN-42/backend"), PathBuf::from("/p/acme/LOGIN-42/front end")];
        let args = strings(&build_args(None, Some("0b1f3c1e"), &dirs));
        assert_eq!(args[..13], BASE_ARGS);
        assert_eq!(
            args[13..],
            ["--resume", "0b1f3c1e", "--add-dir", "/p/acme/LOGIN-42/backend", "--add-dir", "/p/acme/LOGIN-42/front end"]
        );

        let only_dirs = strings(&build_args(None, None, &dirs[..1]));
        assert_eq!(only_dirs[13..], ["--add-dir", "/p/acme/LOGIN-42/backend"]);
    }

    #[test]
    fn user_message_is_one_json_line() {
        let prompt = "Regel 1\nregel \"2\" \\ 👍\r\n\ttab";
        let line = user_message_line(prompt, &[], Path::new("/p")).unwrap();
        assert!(!line.contains('\n') && !line.contains('\r'));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["type"], "user");
        assert_eq!(value["message"]["role"], "user");
        assert_eq!(value["message"]["content"][0]["type"], "text");
        assert_eq!(value["message"]["content"][0]["text"], prompt);
        assert_eq!(value["message"]["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn args_with_a_model() {
        let dirs = [PathBuf::from("/p/backend")];
        let args = strings(&build_args(Some("opus"), Some("abc"), &dirs));
        assert_eq!(args[..13], BASE_ARGS);
        assert_eq!(args[13..], ["--model", "opus", "--resume", "abc", "--add-dir", "/p/backend"]);
        assert_eq!(strings(&build_args(Some("sonnet"), None, &[]))[13..], ["--model", "sonnet"]);
        assert_eq!(strings(&build_args(Some("  "), None, &[])), BASE_ARGS);
    }

    fn png(bytes: &[u8]) -> Attachment {
        Attachment::Image { media_type: "image/png".into(), data: bytes.into(), name: "shot.png".into() }
    }

    #[test]
    fn user_message_with_attachments() {
        let attachments = [
            Attachment::File(PathBuf::from("/p/acme/T-1/backend/app/User.php")),
            png(b"\x89PNG\r\n\x1a\n"),
            Attachment::File(PathBuf::from("notes/todo.md")),
            Attachment::Image { media_type: "image/jpeg".into(), data: vec![0xff, 0xd8, 0xff].into(), name: String::new() },
        ];
        let line = user_message_line("What is wrong here?", &attachments, Path::new("/p/acme/T-1")).unwrap();
        assert!(!line.contains('\n'));
        let value: Value = serde_json::from_str(&line).unwrap();
        let expected = json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": [
                    { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } },
                    { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": "/9j/" } },
                    {
                        "type": "text",
                        "text": "What is wrong here?\n\nAttached files:\n- /p/acme/T-1/backend/app/User.php\n- /p/acme/T-1/notes/todo.md"
                    }
                ]
            }
        });
        assert_eq!(value, expected);
    }

    #[test]
    fn user_message_without_text() {
        // only an image: no empty text block
        let value: Value = serde_json::from_str(&user_message_line("  ", &[png(b"x")], Path::new("/p")).unwrap()).unwrap();
        let content = value["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "image");
        // only a file: the list is the text
        let file = [Attachment::File(PathBuf::from("/p/a.txt"))];
        let value: Value = serde_json::from_str(&user_message_line("", &file, Path::new("/p")).unwrap()).unwrap();
        assert_eq!(value["message"]["content"], json!([{ "type": "text", "text": "Attached files:\n- /p/a.txt" }]));
        // nothing at all
        assert!(user_message_line(" \n", &[], Path::new("/p")).unwrap_err().contains("nothing to send"));
    }

    #[test]
    fn images_are_checked() {
        let cwd = Path::new("/p");
        let at_limit = png(&vec![0u8; MAX_IMAGE_BYTES]);
        assert!(user_message_line("x", &[at_limit], cwd).is_ok());
        let too_big = png(&vec![0u8; MAX_IMAGE_BYTES + 1]);
        let error = user_message_line("x", &[too_big], cwd).unwrap_err();
        assert_eq!(error, "shot.png is too large to attach (5.0 MB, the limit is 5 MB per image)");
        assert!(user_message_line("x", &[png(b"")], cwd).unwrap_err().contains("empty"));
        let bmp = Attachment::Image { media_type: "image/bmp".into(), data: vec![1].into(), name: "a.bmp".into() };
        assert!(user_message_line("x", &[bmp], cwd).unwrap_err().contains("image/bmp is not supported"));
    }

    #[test]
    fn attachments_from_paths() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        for (file, media_type) in
            [("a.png", "image/png"), ("b.JPG", "image/jpeg"), ("c.jpeg", "image/jpeg"), ("d.gif", "image/gif"), ("e.webp", "image/webp")]
        {
            std::fs::write(p.join(file), b"bytes").unwrap();
            let expected =
                Attachment::Image { media_type: media_type.into(), data: b"bytes".to_vec().into(), name: file.into() };
            assert_eq!(attachment_from_path(&p.join(file)), Ok(expected), "{file}");
        }
        for file in ["notes.md", "Makefile", "photo.png.txt", "drawing.svg"] {
            std::fs::write(p.join(file), b"text").unwrap();
            assert_eq!(attachment_from_path(&p.join(file)), Ok(Attachment::File(p.join(file))), "{file}");
        }
        assert!(attachment_from_path(&p.join("nope.png")).unwrap_err().starts_with("Could not read"));
        assert!(attachment_from_path(p).unwrap_err().ends_with("is not a file"));
        let big = std::fs::File::create(p.join("big.png")).unwrap();
        big.set_len(MAX_IMAGE_BYTES as u64 + 1).unwrap(); // sparse
        assert!(attachment_from_path(&p.join("big.png")).unwrap_err().starts_with("big.png is too large to attach"));
    }

    #[test]
    fn interrupt_is_a_control_request() {
        let line = interrupt_line("ws-interrupt-3");
        assert!(!line.contains('\n'));
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["type"], "control_request");
        assert_eq!(value["request_id"], "ws-interrupt-3");
        assert_eq!(value["request"]["subtype"], "interrupt");
        assert_eq!(value["request"]["cancel_queued"], true);
    }

    #[test]
    fn can_use_tool_is_a_permission_request() {
        let line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf /tmp/x"},"tool_use_id":"toolu_1"}}"#;
        assert_eq!(
            parse_line(line),
            vec![ClaudeEvent::PermissionRequest {
                request_id: "r1".into(),
                tool_use_id: Some("toolu_1".into()),
                tool_name: "Bash".into(),
                summary: "rm -rf /tmp/x".into(),
                input: json!({"command": "rm -rf /tmp/x"}),
                always: Vec::new(),
            }]
        );
    }

    #[test]
    fn can_use_tool_without_input_has_no_summary() {
        let line = r#"{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion"}}"#;
        assert_eq!(
            parse_line(line),
            vec![ClaudeEvent::PermissionRequest {
                request_id: "r2".into(),
                tool_use_id: None,
                tool_name: "AskUserQuestion".into(),
                summary: String::new(),
                input: Value::Null,
                always: Vec::new(),
            }]
        );
    }

    #[test]
    fn ask_user_question_is_a_questions_event() {
        // as CLI 2.1.332 sent it (2026-12-18), with one question trimmed
        let line = r#"{"type":"control_request","request_id":"q1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","display_name":"AskUserQuestion","input":{"questions":[{"question":"Which pets do you like?","header":"Pets","options":[{"label":"Cats","description":"Purring"},{"label":"Dogs"}],"multiSelect":true},{"question":"  ","options":[{"label":"x"}]},{"question":"No options?","options":[]}]},"tool_use_id":"toolu_1","requires_user_interaction":true}}"#;
        let events = parse_line(line);
        let [ClaudeEvent::Questions { request_id, questions, input, .. }] = events.as_slice() else {
            panic!("expected Questions, got {events:?}");
        };
        assert_eq!(request_id, "q1");
        assert_eq!(input["questions"].as_array().unwrap().len(), 3, "input is kept whole");
        assert_eq!(
            questions,
            &vec![Question {
                question: "Which pets do you like?".into(),
                header: "Pets".into(),
                options: vec![
                    QuestionOption { label: "Cats".into(), description: "Purring".into() },
                    QuestionOption { label: "Dogs".into(), description: String::new() },
                ],
                multi_select: true,
            }]
        );
    }

    #[test]
    fn questions_response_lines_are_well_formed() {
        let input = json!({"questions": [{"question": "Colour?"}]});
        let answers = [("Colour?".to_string(), "Green, really".to_string())];
        let allow: Value = serde_json::from_str(&questions_response_line("q1", &input, Some(&answers))).unwrap();
        assert_eq!(allow["type"], "control_response");
        assert_eq!(allow["response"]["request_id"], "q1");
        assert_eq!(allow["response"]["response"]["behavior"], "allow");
        assert_eq!(
            allow["response"]["response"]["updatedInput"],
            json!({"questions": [{"question": "Colour?"}], "answers": {"Colour?": "Green, really"}})
        );
        let deny: Value = serde_json::from_str(&questions_response_line("q1", &input, None)).unwrap();
        assert_eq!(deny["response"]["response"]["behavior"], "deny");
        assert!(deny["response"]["response"]["message"].as_str().unwrap().contains("without answering"));
    }

    #[test]
    fn can_use_tool_without_a_request_id_gives_nothing() {
        let line = r#"{"type":"control_request","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"}}}"#;
        assert_eq!(parse_line(line), vec![]);
    }

    #[test]
    fn permission_response_lines_are_well_formed() {
        let input = json!({"command": "rm -rf /tmp/x"});
        let allow = permission_response_line("r1", true, &input, &[]);
        assert!(!allow.contains('\n'));
        let value: Value = serde_json::from_str(&allow).unwrap();
        assert_eq!(value["type"], "control_response");
        assert_eq!(value["response"]["subtype"], "success");
        assert_eq!(value["response"]["request_id"], "r1");
        assert_eq!(value["response"]["response"]["behavior"], "allow");
        assert_eq!(value["response"]["response"]["updatedInput"], input);

        let deny = permission_response_line("r1", false, &input, &[]);
        let value: Value = serde_json::from_str(&deny).unwrap();
        assert_eq!(value["response"]["response"]["behavior"], "deny");
        assert!(value["response"]["response"]["message"].as_str().unwrap().contains("did not allow"));
    }

    #[test]
    fn session_can_cross_threads() {
        fn check<T: Send + Sync>() {}
        check::<Session>();
    }

    #[test]
    fn missing_program_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let result = Session::start_with_program(&dir.path().join("no-claude-here"), dir.path(), &ClaudeOptions::default(), |_| {});
        assert_eq!(result.err().as_deref(), Some(NOT_FOUND));
    }

    #[test]
    fn missing_folder_is_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let result = Session::start_with_program(Path::new("/bin/sh"), &gone, &ClaudeOptions::default(), |_| {});
        assert_eq!(result.err(), Some(format!("Folder not found: {}", gone.display())));
    }

    // -- process plumbing, against a fake CLI --------------------------------------------------

    mod process {
        use super::super::*;
        use std::sync::mpsc::{channel, Receiver};

        /// Stands in for `claude`: logs its arguments and pid, then answers each stdin line with
        /// canned stream-json. The prompt text picks the scenario.
        const FAKE_CLI: &str = r#"
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/args.log"
echo $$ > "$dir/pid"
sid=fake-1
model=claude-fake-1
prev=
for a in "$@"; do
  if [ "$prev" = "--resume" ]; then sid=$a; fi
  if [ "$prev" = "--model" ]; then model=claude-$a-9; fi
  prev=$a
done
deaf=0
init() { printf '{"type":"system","subtype":"init","session_id":"%s","tools":["Read"],"model":"%s"}\n' "$sid" "$model"; }
delta() { printf '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"%s"}},"session_id":"%s","parent_tool_use_id":null}\n' "$1" "$sid"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/stdin.log"
  case "$line" in
    *control_request*)
      if [ "$deaf" = 0 ]; then
        echo '{"type":"control_response","response":{"subtype":"success","request_id":"x","response":{"still_queued":[]}}}'
        echo '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["Request was aborted."],"total_cost_usd":0.001}'
      fi ;;
    *crash*)
      init
      echo "boom: something broke" >&2
      exit 3 ;;
    *quit*)
      init
      exit 0 ;;
    *deaf*)
      deaf=1
      init
      delta "working " ;;
    *hang*)
      init
      delta "working " ;;
    *permcheck*)
      init
      echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t9","name":"Bash","input":{"command":"rm -rf /tmp/x"}}]},"parent_tool_use_id":null}'
      echo '{"type":"control_request","request_id":"perm-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm -rf /tmp/x"}}}'
      IFS= read -r reply
      printf '%s\n' "$reply" >> "$dir/stdin.log"
      case "$reply" in
        *'"behavior":"allow"'*)
          echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t9","content":"removed"}]},"parent_tool_use_id":null}'
          echo '{"type":"result","subtype":"success","is_error":false,"result":"done","total_cost_usd":0.001}' ;;
        *)
          echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t9","content":"denied","is_error":true}]},"parent_tool_use_id":null}'
          echo '{"type":"result","subtype":"success","is_error":false,"result":"not allowed","total_cost_usd":0.001,"permission_denials":[{"tool_name":"Bash"}]}' ;;
      esac ;;
    *)
      init
      echo 'this line is not json'
      delta "Let me look "
      delta "at the code."
      echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Let me look at the code."}]},"parent_tool_use_id":null}'
      echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"backend/composer.json"}}]},"parent_tool_use_id":null}'
      echo '{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"{}"}]},"parent_tool_use_id":null}'
      echo '{"type":"result","subtype":"success","is_error":false,"result":"ok","total_cost_usd":0.0123}'
      ;;
  esac
done
"#;

        struct Fake {
            dir: tempfile::TempDir,
            session: Session,
            events: Receiver<ClaudeEvent>,
        }

        const WAIT: Duration = Duration::from_secs(10);

        impl Fake {
            fn start(resume: Option<&str>, add_dirs: &[PathBuf], interrupt_grace: Duration) -> Fake {
                let options =
                    ClaudeOptions {
                    resume: resume.map(String::from),
                    add_dirs: add_dirs.to_vec(),
                    ..Default::default()
                };
                Fake::start_with(options, interrupt_grace)
            }

            fn start_with(options: ClaudeOptions, interrupt_grace: Duration) -> Fake {
                let dir = tempfile::tempdir().unwrap();
                let script = dir.path().join("fake-claude.sh");
                std::fs::write(&script, FAKE_CLI).unwrap();
                // Run as `sh <script>`: executing a file just written can fail with "text file
                // busy" when another test thread forks at the wrong moment.
                let config =
                    Config { program: PathBuf::from("/bin/sh"), pre_args: vec![script.into()], interrupt_grace };
                let (tx, events) = channel();
                let session = Session::start_with_config(
                    config,
                    dir.path(),
                    &options,
                    Arc::new(move |event| {
                        let _ = tx.send(event);
                    }),
                )
                .unwrap();
                Fake { dir, session, events }
            }

            fn next(&self) -> ClaudeEvent {
                self.events.recv_timeout(WAIT).expect("no event from the fake CLI")
            }

            /// Events up to and including the first that matches.
            fn until(&self, last: impl Fn(&ClaudeEvent) -> bool) -> Vec<ClaudeEvent> {
                let mut seen = Vec::new();
                loop {
                    let event = self.next();
                    let stop = last(&event);
                    seen.push(event);
                    if stop {
                        return seen;
                    }
                }
            }

            fn until_done(&self) -> Vec<ClaudeEvent> {
                self.until(|e| matches!(e, ClaudeEvent::Done { .. }))
            }

            fn assert_quiet(&self) {
                let extra = self.events.recv_timeout(Duration::from_millis(300));
                assert!(extra.is_err(), "unexpected event: {extra:?}");
            }

            fn log(&self, name: &str) -> Vec<String> {
                let text = std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default();
                text.lines().map(String::from).collect()
            }

            fn pid(&self) -> String {
                wait_for(|| self.log("pid").first().cloned())
            }
        }

        fn wait_for<T>(get: impl Fn() -> Option<T>) -> T {
            let deadline = Instant::now() + WAIT;
            loop {
                if let Some(value) = get() {
                    return value;
                }
                assert!(Instant::now() < deadline, "timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn is_running(pid: &str) -> bool {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        }

        fn answer(session_id: &str) -> Vec<ClaudeEvent> {
            let mut events = vec![started(session_id)];
            events.extend(answer_without_init());
            events
        }

        /// What the fake CLI's init gives when it was started without `--model`.
        fn started(session_id: &str) -> ClaudeEvent {
            ClaudeEvent::SessionStarted { session_id: session_id.into(), model: Some("claude-fake-1".into()) }
        }

        /// What follows the session id of a turn (each turn starts with an init).
        fn answer_without_init() -> Vec<ClaudeEvent> {
            vec![
                ClaudeEvent::TurnBegan,
                ClaudeEvent::TextDelta("Let me look ".into()),
                ClaudeEvent::TextDelta("at the code.".into()),
                ClaudeEvent::Text("Let me look at the code.".into()),
                ClaudeEvent::ToolUse { name: "Read".into(), summary: "backend/composer.json".into(), id: Some("t1".into()), parent: None, lines: None, detail: None },
                ClaudeEvent::ToolResult { ok: true, server_url: None, reason: None, output: Some("{}".into()), id: Some("t1".into()) },
                ClaudeEvent::Done { ok: true, cost_usd: Some(0.0123), denied_tools: Vec::new() },
            ]
        }

        #[test]
        fn send_streams_events_in_order() {
            let dirs = [PathBuf::from("/p/backend"), PathBuf::from("/p/frontend")];
            let fake = Fake::start(None, &dirs, INTERRUPT_GRACE);
            assert_eq!(fake.session.session_id(), None);
            fake.session.send("What framework is \"this\"?\nSecond line", &[]).unwrap();
            assert_eq!(fake.until_done(), answer("fake-1"));
            assert_eq!(fake.session.session_id().as_deref(), Some("fake-1"));

            let expected_args = strings_of(&super::build_args(None, None, &dirs)).join(" ");
            assert_eq!(fake.log("args.log"), [expected_args]);

            // the prompt arrived as one JSON line
            let stdin = fake.log("stdin.log");
            assert_eq!(stdin.len(), 1);
            let value: Value = serde_json::from_str(&stdin[0]).unwrap();
            assert_eq!(value["message"]["content"][0]["text"], "What framework is \"this\"?\nSecond line");
        }

        fn strings_of(args: &[OsString]) -> Vec<String> {
            args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
        }

        #[test]
        fn attachments_reach_the_cli_and_a_refused_one_sends_nothing() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            let too_big =
                Attachment::Image { media_type: "image/png".into(), data: vec![0; MAX_IMAGE_BYTES + 1].into(), name: "big.png".into() };
            assert!(fake.session.send("look", &[too_big]).unwrap_err().contains("too large"));
            fake.assert_quiet();

            let attachments = [
                Attachment::File(PathBuf::from("src/main.rs")),
                Attachment::Image { media_type: "image/png".into(), data: b"png".to_vec().into(), name: "a.png".into() },
            ];
            fake.session.send("look", &attachments).unwrap();
            assert_eq!(fake.until_done(), answer("fake-1"));
            let stdin = fake.log("stdin.log");
            assert_eq!(stdin.len(), 1);
            let value: Value = serde_json::from_str(&stdin[0]).unwrap();
            let content = &value["message"]["content"];
            assert_eq!(content[0]["source"]["data"], "cG5n");
            let file = fake.dir.path().join("src/main.rs");
            assert_eq!(content[1]["text"], format!("look\n\nAttached files:\n- {}", file.display()));
        }

        #[test]
        fn set_model_restarts_on_the_next_send_and_resumes() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            assert_eq!(fake.session.model(), None);
            fake.session.send("hi", &[]).unwrap();
            assert_eq!(fake.until_done(), answer("fake-1"));
            let first_pid = fake.pid();

            fake.session.set_model(Some(" opus ".into()));
            assert_eq!(fake.session.model().as_deref(), Some("opus"));
            // nothing happens until the next prompt
            assert_eq!(fake.log("args.log").len(), 1);
            assert!(is_running(&first_pid));

            fake.session.send("again", &[]).unwrap();
            // the same session id, reported again because the model changed
            let with_model = |model: &str| {
                let mut events = vec![
                    ClaudeEvent::ProcessReplaced,
                    ClaudeEvent::SessionStarted { session_id: "fake-1".into(), model: Some(model.into()) },
                ];
                events.extend(answer_without_init());
                events
            };
            assert_eq!(fake.until_done(), with_model("claude-opus-9"));
            let args = fake.log("args.log");
            assert_eq!(args.len(), 2, "{args:?}");
            assert!(!args[0].contains("--model"));
            assert!(args[1].ends_with("--model opus --resume fake-1"), "{}", args[1]);
            wait_for(|| (!is_running(&first_pid)).then_some(()));
            fake.assert_quiet(); // replacing the process is not reported as a crash
            assert_eq!(fake.session.session_id().as_deref(), Some("fake-1"));

            // the same model again: the process stays
            fake.session.set_model(Some("opus".into()));
            fake.session.send("third", &[]).unwrap();
            assert_eq!(fake.until_done(), answer_without_init());
            assert_eq!(fake.log("args.log").len(), 2);

            // back to the default
            fake.session.set_model(None);
            fake.session.send("fourth", &[]).unwrap();
            assert_eq!(fake.until_done(), with_model("claude-fake-1"));
            let args = fake.log("args.log");
            assert_eq!(args.len(), 3, "{args:?}");
            assert!(!args[2].contains("--model") && args[2].ends_with("--resume fake-1"), "{}", args[2]);
        }

        #[test]
        fn effort_and_permission_mode_restart_on_the_next_send_and_resume() {
            let fake = Fake::start_with(
                ClaudeOptions { effort: Some("high".into()), permission_mode: Some("plan".into()), ..Default::default() },
                INTERRUPT_GRACE,
            );
            assert_eq!(fake.session.effort().as_deref(), Some("high"));
            assert_eq!(fake.session.permission_mode(), "plan");
            fake.session.send("hi", &[]).unwrap();
            assert_eq!(fake.until_done(), answer("fake-1"));
            let first_pid = fake.pid();
            let args = fake.log("args.log");
            assert!(args[0].contains(&format!("--permission-mode plan --permission-prompt-tool stdio --settings {} --effort high", super::SETTINGS)), "{}", args[0]);

            fake.session.set_effort(Some(" Max ".into()));
            assert_eq!(fake.session.effort().as_deref(), Some("max"));
            // nothing happens until the next prompt
            assert_eq!(fake.log("args.log").len(), 1);
            assert!(is_running(&first_pid));
            fake.session.send("again", &[]).unwrap();
            // the model did not change: no new SessionStarted
            assert_eq!(fake.next(), ClaudeEvent::ProcessReplaced);
            assert_eq!(fake.until_done(), answer_without_init());
            let args = fake.log("args.log");
            assert_eq!(args.len(), 2, "{args:?}");
            assert!(args[1].ends_with(&format!("--permission-mode plan --permission-prompt-tool stdio --settings {} --effort max --resume fake-1", super::SETTINGS)), "{}", args[1]);
            wait_for(|| (!is_running(&first_pid)).then_some(()));
            fake.assert_quiet();

            // full access, and the effort back to the CLI's default
            fake.session.set_permission_mode(Some(FULL_ACCESS_MODE.into()));
            fake.session.set_effort(Some("bogus".into()));
            assert_eq!(fake.session.effort(), None);
            assert_eq!(fake.session.permission_mode(), "bypassPermissions");
            fake.session.send("third", &[]).unwrap();
            assert_eq!(fake.next(), ClaudeEvent::ProcessReplaced);
            assert_eq!(fake.until_done(), answer_without_init());
            let args = fake.log("args.log");
            assert_eq!(args.len(), 3, "{args:?}");
            assert!(args[2].ends_with(&format!("--permission-mode bypassPermissions --permission-prompt-tool stdio --settings {} --resume fake-1", super::SETTINGS)), "{}", args[2]);

            // the same choices again: the process stays
            fake.session.set_permission_mode(Some("bypassPermissions".into()));
            fake.session.set_effort(None);
            fake.session.send("fourth", &[]).unwrap();
            assert_eq!(fake.until_done(), answer_without_init());
            assert_eq!(fake.log("args.log").len(), 3);
            assert_eq!(fake.session.session_id().as_deref(), Some("fake-1"));
        }

        #[test]
        fn a_model_given_at_start_is_passed() {
            let fake = Fake::start_with(
                ClaudeOptions { model: Some("sonnet".into()), resume: Some("abc".into()), ..Default::default() },
                INTERRUPT_GRACE,
            );
            assert_eq!(fake.session.model().as_deref(), Some("sonnet"));
            let file = fake.dir.path().join("args.log");
            let args = wait_for(|| std::fs::read_to_string(&file).ok().filter(|text| text.ends_with('\n')));
            assert!(args.trim_end().ends_with("--model sonnet --resume abc"), "{args}");
        }

        #[test]
        fn second_prompt_uses_the_same_process() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            fake.session.send("one", &[]).unwrap();
            assert_eq!(fake.until_done(), answer("fake-1"));
            fake.session.send("two", &[]).unwrap();
            // init is printed again by the fake; the same id is not reported twice
            assert_eq!(fake.until_done(), answer_without_init());
            assert_eq!(fake.log("args.log").len(), 1);
            assert_eq!(fake.log("stdin.log").len(), 2);
        }

        #[test]
        fn resume_is_passed_and_reported_at_once() {
            let fake = Fake::start(Some("abc-123"), &[], INTERRUPT_GRACE);
            assert_eq!(fake.next(), ClaudeEvent::SessionStarted { session_id: "abc-123".into(), model: None });
            assert_eq!(fake.session.session_id().as_deref(), Some("abc-123"));
            fake.session.send("hi", &[]).unwrap();
            // the same id again, now with the model the CLI reports: emitted once more
            assert_eq!(fake.until_done(), answer("abc-123"));
            fake.session.send("again", &[]).unwrap();
            assert_eq!(fake.until_done(), answer_without_init());
            let args = fake.log("args.log");
            assert_eq!(args.len(), 1);
            assert!(args[0].ends_with("--resume abc-123"), "{}", args[0]);
        }

        #[test]
        fn stop_interrupts_the_turn_and_keeps_the_process() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            fake.session.send("hang", &[]).unwrap();
            fake.until(|e| matches!(e, ClaudeEvent::TextDelta(_)));
            let pid = fake.pid();

            fake.session.stop();
            fake.session.stop(); // a second click changes nothing
            // the fake's result says is_error with an error text: neither is passed on as Error
            assert_eq!(fake.next(), ClaudeEvent::Done { ok: false, cost_usd: Some(0.001), denied_tools: Vec::new() });
            fake.assert_quiet();

            let stdin = fake.log("stdin.log");
            assert_eq!(stdin.len(), 2, "{stdin:?}");
            let request: Value = serde_json::from_str(&stdin[1]).unwrap();
            assert_eq!(request["type"], "control_request");
            assert_eq!(request["request"]["subtype"], "interrupt");

            // same process answers the next prompt
            fake.session.send("again", &[]).unwrap();
            assert_eq!(fake.until_done(), answer_without_init());
            assert_eq!(fake.log("args.log").len(), 1);
            assert!(is_running(&pid));
        }

        #[test]
        fn stop_kills_a_deaf_process_and_send_resumes() {
            let fake = Fake::start(None, &[], Duration::from_millis(200));
            fake.session.send("deaf", &[]).unwrap();
            assert_eq!(
                fake.until(|e| matches!(e, ClaudeEvent::TextDelta(_))),
                vec![started("fake-1"), ClaudeEvent::TurnBegan, ClaudeEvent::TextDelta("working ".into())]
            );
            let first_pid = fake.pid();

            fake.session.stop();
            assert_eq!(fake.next(), ClaudeEvent::ProcessReplaced);
            assert_eq!(fake.next(), ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() });
            wait_for(|| (!is_running(&first_pid)).then_some(()));
            fake.assert_quiet(); // the kill is not reported as a crash

            fake.session.send("continue", &[]).unwrap();
            assert_eq!(fake.next(), ClaudeEvent::ProcessReplaced);
            assert_eq!(fake.until_done(), answer_without_init());
            let args = fake.log("args.log");
            assert_eq!(args.len(), 2, "{args:?}");
            assert!(!args[0].contains("--resume"));
            assert!(args[1].ends_with("--resume fake-1"), "{}", args[1]);
            assert_ne!(fake.pid(), first_pid);
            assert_eq!(fake.session.session_id().as_deref(), Some("fake-1"));
        }

        #[test]
        fn stop_when_idle_does_nothing() {
            let fake = Fake::start(None, &[], Duration::from_millis(100));
            fake.session.stop();
            fake.session.send("hi", &[]).unwrap();
            assert_eq!(fake.until_done(), answer("fake-1"));
            fake.session.stop();
            fake.assert_quiet();
            assert_eq!(fake.log("stdin.log").len(), 1); // no control request was written
            assert!(is_running(&fake.pid()));
        }

        #[test]
        fn respond_permission_allow_writes_the_control_response_and_the_call_runs() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            fake.session.send("permcheck", &[]).unwrap();
            let request = fake.until(|e| matches!(e, ClaudeEvent::PermissionRequest { .. }));
            let ClaudeEvent::PermissionRequest { request_id, tool_name, input, .. } = &request[3] else {
                panic!("expected a PermissionRequest, got {request:?}");
            };
            assert_eq!(request_id, "perm-1");
            assert_eq!(tool_name, "Bash");
            assert_eq!(input, &json!({"command": "rm -rf /tmp/x"}));

            fake.session.respond_permission(request_id, true, input);
            assert_eq!(
                fake.until_done(),
                vec![ClaudeEvent::ToolResult { ok: true, server_url: None, reason: None, output: Some("removed".into()), id: Some("t9".into()) }, ClaudeEvent::Done { ok: true, cost_usd: Some(0.001), denied_tools: Vec::new() }]
            );

            let stdin = fake.log("stdin.log");
            assert_eq!(stdin.len(), 2, "{stdin:?}");
            let response: Value = serde_json::from_str(&stdin[1]).unwrap();
            assert_eq!(response["type"], "control_response");
            assert_eq!(response["response"]["request_id"], "perm-1");
            assert_eq!(response["response"]["response"]["behavior"], "allow");
            assert_eq!(response["response"]["response"]["updatedInput"], json!({"command": "rm -rf /tmp/x"}));
        }

        #[test]
        fn respond_permission_deny_writes_the_control_response_and_the_call_is_refused() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            fake.session.send("permcheck", &[]).unwrap();
            let request = fake.until(|e| matches!(e, ClaudeEvent::PermissionRequest { .. }));
            let ClaudeEvent::PermissionRequest { request_id, input, .. } = &request[3] else {
                panic!("expected a PermissionRequest, got {request:?}");
            };

            fake.session.respond_permission(request_id, false, input);
            assert_eq!(
                fake.until_done(),
                vec![
                    ClaudeEvent::ToolResult { ok: false, server_url: None, reason: Some("denied".into()), output: Some("denied".into()), id: Some("t9".into()) },
                    ClaudeEvent::Done { ok: true, cost_usd: Some(0.001), denied_tools: vec!["Bash".into()] }
                ]
            );

            let response: Value = serde_json::from_str(&fake.log("stdin.log")[1]).unwrap();
            assert_eq!(response["response"]["response"]["behavior"], "deny");
            assert!(response["response"]["response"]["message"].as_str().unwrap().contains("did not allow"));
        }

        #[test]
        fn crash_reports_stderr_and_send_fails_afterwards() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            assert!(!fake.session.has_exited());
            fake.session.send("crash", &[]).unwrap();
            let events = fake.until(|e| matches!(e, ClaudeEvent::Error(_)));
            assert!(fake.session.has_exited());
            assert_eq!(
                events,
                vec![
                    started("fake-1"),
                    ClaudeEvent::TurnBegan,
                    ClaudeEvent::Error("boom: something broke".into())
                ]
            );
            let error = fake.session.send("hello?", &[]).unwrap_err();
            assert!(error.contains("exited"), "{error}");
            fake.session.stop(); // nothing to stop
            fake.assert_quiet();
            assert_eq!(fake.log("args.log").len(), 1); // not restarted
        }

        #[test]
        fn clean_exit_in_the_middle_of_a_turn_is_an_error() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            fake.session.send("quit", &[]).unwrap();
            let events = fake.until(|e| matches!(e, ClaudeEvent::Error(_)));
            assert_eq!(events.last(), Some(&ClaudeEvent::Error("Claude exited before the turn was finished".into())));
            assert!(fake.session.send("hello?", &[]).is_err());
        }

        #[test]
        fn drop_stops_the_process() {
            let fake = Fake::start(None, &[], INTERRUPT_GRACE);
            fake.session.send("hang", &[]).unwrap();
            fake.until(|e| matches!(e, ClaudeEvent::TextDelta(_)));
            let pid = fake.pid();
            assert!(is_running(&pid));

            let Fake { session, events, dir } = fake;
            drop(session);
            assert!(!is_running(&pid));
            // the callback (and with it the sender) is gone once every thread has ended
            let deadline = Instant::now() + WAIT;
            loop {
                match events.recv_timeout(Duration::from_millis(50)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(event) => panic!("event after drop: {event:?}"),
                    Err(_) => assert!(Instant::now() < deadline, "threads still alive"),
                }
            }
            drop(dir);
        }

        #[test]
        fn drop_while_a_stop_is_pending() {
            let fake = Fake::start(None, &[], Duration::from_secs(30));
            fake.session.send("deaf", &[]).unwrap();
            fake.until(|e| matches!(e, ClaudeEvent::TextDelta(_)));
            let pid = fake.pid();
            fake.session.stop();
            let started = Instant::now();
            drop(fake.session);
            assert!(started.elapsed() < Duration::from_secs(10), "drop waited for the watchdog");
            assert!(!is_running(&pid));
        }

        #[test]
        fn callback_may_call_the_session() {
            // The UI's callback sends the next prompt from inside the Done event.
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("fake-claude.sh");
            std::fs::write(&script, FAKE_CLI).unwrap();
            let config = Config {
                program: PathBuf::from("/bin/sh"),
                pre_args: vec![script.into()],
                interrupt_grace: INTERRUPT_GRACE,
            };
            let slot: Arc<Mutex<Option<Session>>> = Arc::new(Mutex::new(None));
            let (tx, rx) = channel();
            let for_callback = slot.clone();
            let dones = std::sync::atomic::AtomicUsize::new(0);
            let session = Session::start_with_config(
                config,
                dir.path(),
                &ClaudeOptions::default(),
                Arc::new(move |event| {
                    if matches!(event, ClaudeEvent::Done { .. })
                        && dones.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
                    {
                        if let Some(session) = lock(&for_callback).as_ref() {
                            session.stop();
                            session.send("from the callback", &[]).unwrap();
                        }
                    }
                    let _ = tx.send(event);
                }),
            )
            .unwrap();
            *lock(&slot) = Some(session);
            lock(&slot).as_ref().unwrap().send("first", &[]).unwrap();

            let mut dones_seen = 0;
            while dones_seen < 2 {
                if matches!(rx.recv_timeout(WAIT).unwrap(), ClaudeEvent::Done { ok: true, .. }) {
                    dones_seen += 1;
                }
            }
            let session = lock(&slot).take();
            drop(session);
        }
    }
}
