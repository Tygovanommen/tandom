//! A Codex CLI (OpenAI) conversation: one `codex exec --json` process per turn, parsed into the
//! same [`ClaudeEvent`]s as a Claude session, so the panel shows both alike.
//!
//! ```text
//! codex exec [-i <image>]... --json --skip-git-repo-check -c approval_policy="never"
//!            -s <sandbox> [-m <model>] [-c model_reasoning_effort="<level>"]
//!            [--add-dir <dir>]... [resume <thread id>] -
//! ```
//!
//! The prompt goes in on stdin (the `-`); stdin is closed after it. The first turn prints the
//! new thread's id (`thread.started`), and every later turn passes it to `resume`.
//!
//! # What was checked, and against what
//!
//! Run by hand on 2026-12-17 against codex-cli 0.177.4 (the copy inside ChatGPT.app, signed in
//! with a ChatGPT account), in an empty folder outside any git repository:
//!
//! - `codex exec --help` and `codex exec resume --help`: every flag used here exists. `resume`
//!   has no `-s` or `--add-dir` of its own; given before `resume` they apply to the resumed turn
//!   (a thread started `read-only` wrote a file when resumed with `-s workspace-write`).
//! - The JSONL on stdout: `thread.started {thread_id}`, `turn.started`, `item.started` /
//!   `item.completed` with items of type `agent_message {text, phase}`,
//!   `command_execution {command, aggregated_output, exit_code, status}` and
//!   `file_change {changes: [{path, kind}], status}`, then `turn.completed {usage}`. There are
//!   no text deltas: an `agent_message` arrives whole. No cost is reported, only tokens.
//! - A refused model gives `error {message}` and `turn.failed {error: {message}}`, exit code 0.
//!   A thread id that does not exist gives no JSON at all, "Error: thread/resume: …" on stderr
//!   and exit code 1. A model unknown to the CLI also gives an `item.completed` with an item of
//!   type `error` (a warning; the turn goes on), which is not shown.
//! - SIGINT during a command of a resumed turn: the process exits with code 1 within a second,
//!   without `turn.failed`, and the command it ran (`sleep 60`) is gone as well. During the
//!   first turn of a new thread, started from the app, it ignored SIGINT (twice) and SIGTERM
//!   for over 30 seconds; only SIGKILL ended it, and its command, which runs in a session of its
//!   own, lived on. So [`Session::stop`] kills it after [`STOP_GRACE`] and then ends the
//!   processes it had started (see [`crate::proc::terminate`]).
//! - `-i <png>` with a prompt about the picture: the answer named its colour.
//!   `-c model_reasoning_effort="low"` was accepted.
//! - Without `-c approval_policy="never"` stderr warns that `codex exec` rejects every approval
//!   request because nobody can answer; with it, what the sandbox does not allow simply fails
//!   and the model is told.
//! - The models offered come from `~/.codex/models_cache.json`, which the CLI keeps up to date
//!   (entries with `"visibility": "list"`, ordered by `priority`); an undocumented file, so
//!   only "Default" is offered when it can not be read.
//! - History: `~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`. Its first line is
//!   `session_meta` with `payload.cwd` (the real path, e.g. `/private/tmp/…`); the conversation
//!   is in `event_msg` lines with `payload.type == "item_completed"`, items `UserMessage`,
//!   `AgentMessage`, `CommandExecution` and `FileChange`. Undocumented as well: best effort.
//!
//! Not checked: what a CLI that is not signed in prints, and `mcp_tool_call` / `web_search`
//! items (parsed after the published `codex exec --json` item types, shown as tool rows).

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::Value;

use crate::agent::{Attachment, ClaudeEvent, ClaudeOptions, PastSession, Provider, TranscriptItem};
use crate::app_tools::Access;
use crate::state::McpServerConfig;
use crate::agent::clean_model;
use crate::claude::{tool_detail, tool_result_text, IMAGE_MEDIA_TYPES, MAX_IMAGE_BYTES, OUTPUT_CHARS};
use crate::proc::{collect_stderr, join_within, lock, signal, terminate, TERM_GRACE};
use crate::text::{capped, one_line, str_field};

/// The error when no `codex` program can be found.
pub const NOT_FOUND: &str =
    "Codex CLI not found; install it (npm install -g @openai/codex) or the ChatGPT app, then run `codex login` once";

/// How long [`Session::stop`] waits for the CLI to end the turn before the process is killed.
/// A resumed turn ends within a second; the first turn of a thread may not end at all.
pub const STOP_GRACE: Duration = Duration::from_secs(3);

/// The sandbox modes `codex exec -s` takes, as its help lists them.
pub const SANDBOX_MODES: &[&str] = &["read-only", "workspace-write", "danger-full-access"];

/// The sandbox mode without a sandbox.
pub const FULL_ACCESS_MODE: &str = "danger-full-access";

/// The mode used when none, or one this app does not offer, is given.
pub const DEFAULT_SANDBOX: &str = "workspace-write";

/// The reasoning levels the models in the CLI's model list support (`low` to `max`).
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Longest tool summary, in characters.
const SUMMARY_CHARS: usize = 80;

/// Transcripts over this size are not loaded.
const TRANSCRIPT_BYTES: u64 = 30 * 1024 * 1024;

/// `mode` when it is one of [`SANDBOX_MODES`] (surrounding blanks ignored), else
/// [`DEFAULT_SANDBOX`].
pub fn sandbox_arg(mode: Option<&str>) -> &'static str {
    let mode = mode.map(str::trim).unwrap_or_default();
    SANDBOX_MODES.iter().copied().find(|known| *known == mode).unwrap_or(DEFAULT_SANDBOX)
}

/// What a session in `sandbox` may do with Tandom's own tools. Nobody can approve a call here, and
/// a command in Tandom's terminals is outside the sandbox.
fn own_tools_access(sandbox: &str) -> Access {
    match sandbox {
        FULL_ACCESS_MODE => Access::All,
        "read-only" => Access::Look,
        _ => Access::NoCommands,
    }
}

/// `effort` when it is one of [`EFFORTS`] (blanks and case ignored), else `None`: the CLI's own.
pub fn effort_arg(effort: Option<&str>) -> Option<&'static str> {
    let effort = effort.map(str::trim)?;
    EFFORTS.iter().copied().find(|known| known.eq_ignore_ascii_case(effort))
}

/// The `codex` on the PATH, else the copy that comes with the ChatGPT desktop app.
pub fn find_program() -> Option<PathBuf> {
    crate::env::find("codex").or_else(|| bundled_programs().into_iter().find(|path| path.is_file()))
}

/// Where apps bring their own copy of the CLI.
fn bundled_programs() -> Vec<PathBuf> {
    let mut found = Vec::new();
    if cfg!(target_os = "macos") {
        let mut apps = vec![PathBuf::from("/Applications")];
        if let Some(home) = dirs::home_dir() {
            apps.push(home.join("Applications"));
        }
        for dir in apps {
            found.push(dir.join("ChatGPT.app/Contents/Resources/codex-cli/bin/codex"));
        }
    }
    found
}

/// `$CODEX_HOME`, else `~/.codex`.
pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".codex"))
}

// ---------------------------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------------------------

/// The models the CLI lists for the signed-in account, as `(id, label)`, from its model cache.
/// Empty when the cache can not be read.
pub fn listed_models() -> Vec<(String, String)> {
    std::fs::read_to_string(codex_home().join("models_cache.json")).map(|text| models_from_cache(&text)).unwrap_or_default()
}

/// The entries of a `models_cache.json` with `"visibility": "list"`, by `priority`.
pub fn models_from_cache(text: &str) -> Vec<(String, String)> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(models) = value.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut listed: Vec<(i64, String, String)> = models
        .iter()
        .filter(|model| str_field(model, "visibility") == Some("list"))
        .filter_map(|model| {
            let slug = str_field(model, "slug")?.trim();
            if slug.is_empty() {
                return None;
            }
            let label = str_field(model, "display_name").map(str::trim).filter(|l| !l.is_empty()).unwrap_or(slug);
            let priority = model.get("priority").and_then(Value::as_i64).unwrap_or(i64::MAX);
            Some((priority, slug.to_string(), label.to_string()))
        })
        .collect();
    listed.sort_by_key(|a| a.0);
    let mut out: Vec<(String, String)> = Vec::new();
    for (_, slug, label) in listed {
        if !out.iter().any(|(known, _)| *known == slug) {
            out.push((slug, label));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

/// Turns the lines of one `codex exec --json` run into events. Keeps what it needs between
/// lines: which tool items were already shown, and the last error message.
#[derive(Debug, Default)]
pub struct Parser {
    /// Tool items shown as started, with how many rows each gave (a file change gives one row
    /// per file).
    open: Vec<(String, usize)>,
    /// The `message` of the last top-level `error` line; reported if the process ends without
    /// `turn.failed`.
    pub last_error: Option<String>,
    /// `turn.completed` or `turn.failed` was seen.
    pub finished: bool,
}

impl Parser {
    /// The events of one stdout line. Unknown or malformed lines give none; never panics.
    pub fn line(&mut self, line: &str) -> Vec<ClaudeEvent> {
        let line = line.trim();
        if line.is_empty() {
            return Vec::new();
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match str_field(&value, "type") {
            Some("thread.started") => match str_field(&value, "thread_id").filter(|id| !id.is_empty()) {
                Some(id) => vec![ClaudeEvent::SessionStarted { session_id: id.to_string(), model: None }],
                None => Vec::new(),
            },
            Some("item.started") => match value.get("item") {
                Some(item) => self.item_started(item),
                None => Vec::new(),
            },
            // only the plan is updated in place (`todo_list`, see `crate::todos`)
            Some("item.updated") => value.get("item").and_then(crate::todos::codex_item).map(ClaudeEvent::Todo).into_iter().collect(),
            Some("item.completed") => match value.get("item") {
                Some(item) => self.item_completed(item),
                None => Vec::new(),
            },
            Some("turn.completed") => {
                self.finished = true;
                let mut events = Vec::new();
                // `input_tokens` already counts the cached ones (`cached_input_tokens`)
                if let Some(usage) = value.get("usage") {
                    let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
                    let (input, output) = (field("input_tokens"), field("output_tokens"));
                    if input > 0 || output > 0 {
                        events.push(ClaudeEvent::Usage { message_id: None, input, output });
                    }
                }
                events.push(ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() });
                events
            }
            Some("turn.failed") => {
                self.finished = true;
                let message = value
                    .get("error")
                    .and_then(|error| str_field(error, "message"))
                    .map(str::to_string)
                    .or_else(|| self.last_error.clone())
                    .unwrap_or_else(|| "Codex could not finish the turn".to_string());
                vec![ClaudeEvent::Error(message), ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() }]
            }
            Some("error") => {
                if let Some(message) = str_field(&value, "message").map(str::trim).filter(|m| !m.is_empty()) {
                    self.last_error = Some(message.to_string());
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn item_started(&mut self, item: &Value) -> Vec<ClaudeEvent> {
        if let Some(step) = crate::todos::codex_item(item) {
            return vec![ClaudeEvent::Todo(step)];
        }
        let uses = tool_uses(item);
        if uses.is_empty() {
            return Vec::new();
        }
        let id = str_field(item, "id").unwrap_or_default().to_string();
        self.open.push((id, uses.len()));
        uses
    }

    fn item_completed(&mut self, item: &Value) -> Vec<ClaudeEvent> {
        if str_field(item, "type") == Some("agent_message") {
            return match str_field(item, "text").filter(|text| !text.trim().is_empty()) {
                Some(text) => vec![ClaudeEvent::Text(text.to_string())],
                None => Vec::new(),
            };
        }
        if let Some(step) = crate::todos::codex_item(item) {
            return vec![ClaudeEvent::Todo(step)];
        }
        let id = str_field(item, "id").unwrap_or_default();
        let mut events = Vec::new();
        let rows = match self.open.iter().position(|(open, _)| open == id) {
            Some(at) => self.open.remove(at).1,
            None => {
                // a tool item that was not announced: show it now
                let uses = tool_uses(item);
                let rows = uses.len();
                events.extend(uses);
                rows
            }
        };
        if rows > 0 {
            let ok = tool_ok(item);
            // a command's output may announce the dev server it started
            let output = match str_field(item, "type") {
                Some("command_execution") => str_field(item, "aggregated_output").unwrap_or_default(),
                _ => "",
            };
            let server_url = crate::dev_server::announced_url(output);
            let shown = match str_field(item, "type") {
                Some("mcp_tool_call") => mcp_output(item),
                _ => capped(output, OUTPUT_CHARS),
            };
            events.extend((0..rows).map(|_| ClaudeEvent::ToolResult { ok, server_url: server_url.clone(), reason: None, output: shown.clone(), id: None }));
            // web pages the command opened through Tandom's `open`
            events.extend(crate::browser_shim::opened_urls(output).into_iter().map(ClaudeEvent::OpenUrl));
        }
        events
    }
}

/// The tool rows an item gives when it starts; none for items that are not tool calls.
fn tool_uses(item: &Value) -> Vec<ClaudeEvent> {
    let tool = |name: &str, summary: String| ClaudeEvent::ToolUse { name: name.to_string(), summary, id: None, parent: None, lines: None, detail: None };
    let detailed = |name: &str, summary: String, detail: Option<String>| ClaudeEvent::ToolUse { name: name.to_string(), summary, id: None, parent: None, lines: None, detail };
    match str_field(item, "type") {
        Some("command_execution") => {
            let command = shell_command(str_field(item, "command").unwrap_or_default());
            vec![detailed("Bash", one_line(&command, SUMMARY_CHARS), capped(&command, OUTPUT_CHARS))]
        }
        Some("file_change") => item
            .get("changes")
            .and_then(Value::as_array)
            .map(|changes| {
                changes
                    .iter()
                    .map(|change| tool(change_tool(str_field(change, "kind")), str_field(change, "path").unwrap_or_default().to_string()))
                    .collect()
            })
            .unwrap_or_default(),
        Some("mcp_tool_call") => {
            let server = str_field(item, "server").unwrap_or_default();
            let name = str_field(item, "tool").unwrap_or_default();
            let name = format!("mcp__{server}__{name}");
            let detail = item.get("arguments").and_then(|arguments| tool_detail(&name, arguments));
            let summary = item.get("arguments").map(|arguments| crate::claude::tool_summary(&name, arguments)).unwrap_or_default();
            vec![detailed(&name, summary, detail)]
        }
        Some("web_search") => vec![tool("WebSearch", one_line(str_field(item, "query").unwrap_or_default(), SUMMARY_CHARS))],
        _ => Vec::new(),
    }
}

/// What an MCP call gave back: the text of its `result.content` blocks, or its `error.message`.
fn mcp_output(item: &Value) -> Option<String> {
    let error = item.get("error").and_then(|error| str_field(error, "message"));
    let text = error.map(String::from).or_else(|| item.get("result").map(tool_result_text))?;
    capped(&text, OUTPUT_CHARS)
}

/// Whether a finished tool item succeeded.
fn tool_ok(item: &Value) -> bool {
    let status = str_field(item, "status").unwrap_or_default();
    if matches!(status, "failed" | "declined" | "rejected") {
        return false;
    }
    match str_field(item, "type") {
        Some("command_execution") => item.get("exit_code").and_then(Value::as_i64) == Some(0),
        Some("file_change") | Some("mcp_tool_call") => status == "completed",
        _ => true,
    }
}

/// The tool name the panel knows for a file change of this kind.
fn change_tool(kind: Option<&str>) -> &'static str {
    match kind {
        Some("add") => "Write",
        Some("delete") => "Delete",
        _ => "Edit",
    }
}

/// The command without the shell around it: `/bin/zsh -lc 'cat a.txt'` gives `cat a.txt`.
pub fn shell_command(command: &str) -> String {
    let command = command.trim();
    let mut parts = command.splitn(3, ' ');
    let (Some(shell), Some(flag), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
        return command.to_string();
    };
    let shell_name = shell.rsplit('/').next().unwrap_or(shell);
    if !matches!(shell_name, "sh" | "bash" | "zsh") || !matches!(flag, "-c" | "-lc") {
        return command.to_string();
    }
    let rest = rest.trim();
    if let Some(inner) = rest.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        return inner.replace("'\\''", "'");
    }
    if let Some(inner) = rest.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return inner.replace("\\\"", "\"").replace("\\\\", "\\").replace("\\$", "$").replace("\\`", "`");
    }
    rest.to_string()
}

// ---------------------------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------------------------

/// What the next turn runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// `-m`; `None` is the CLI's default.
    pub model: Option<String>,
    /// `model_reasoning_effort`, one of [`EFFORTS`]; `None` is the CLI's default.
    pub effort: Option<String>,
    /// `-s`, one of [`SANDBOX_MODES`].
    pub sandbox: String,
}

impl Default for Launch {
    fn default() -> Self {
        Launch { model: None, effort: None, sandbox: DEFAULT_SANDBOX.to_string() }
    }
}

impl Launch {
    fn from_options(options: &ClaudeOptions) -> Launch {
        Launch {
            model: clean_model(options.model.as_deref()),
            effort: effort_arg(options.effort.as_deref()).map(String::from),
            sandbox: sandbox_arg(options.permission_mode.as_deref()).to_string(),
        }
    }
}

/// The arguments for one turn. `images` are files to attach. `add_dirs` are only passed with
/// `workspace-write`: they are made writable, which means nothing in the other modes. `mcp_servers`
/// (only the enabled ones) become `-c mcp_servers.<name>.*` config overrides, the same way
/// `approval_policy` and `model_reasoning_effort` already are below — **not verified against a
/// real `codex` CLI** (none is installed where this was written; see the module docs' "What was
/// checked" section, which this was not part of).
pub fn build_args(launch: &Launch, resume: Option<&str>, add_dirs: &[PathBuf], images: &[PathBuf], mcp_servers: &[McpServerConfig]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["exec".into()];
    // `-i` takes several values: each is ended by the next flag
    for image in images {
        args.push("-i".into());
        args.push(image.into());
    }
    let sandbox = sandbox_arg(Some(&launch.sandbox));
    for arg in ["--json", "--skip-git-repo-check", "-c", "approval_policy=\"never\"", "-s", sandbox] {
        args.push(arg.into());
    }
    args.extend(mcp_server_overrides(&crate::app_tools::limited(mcp_servers, own_tools_access(sandbox))));
    if let Some(model) = clean_model(launch.model.as_deref()) {
        args.push("-m".into());
        args.push(model.into());
    }
    if let Some(effort) = effort_arg(launch.effort.as_deref()) {
        args.push("-c".into());
        args.push(format!("model_reasoning_effort=\"{effort}\"").into());
    }
    if sandbox == "workspace-write" {
        for dir in add_dirs {
            args.push("--add-dir".into());
            args.push(dir.into());
        }
    }
    if let Some(id) = resume.map(str::trim).filter(|id| !id.is_empty()) {
        args.push("resume".into());
        args.push(id.into());
    }
    args.push("-".into());
    args
}

/// `-c mcp_servers.<name>.command="..."` (and `.args`, `.env.<KEY>`) for each enabled, named
/// server, using TOML value syntax (a quoted string or array of quoted strings) the same way
/// `approval_policy="never"` already does above.
fn mcp_server_overrides(servers: &[McpServerConfig]) -> Vec<OsString> {
    let mut args = Vec::new();
    for server in servers.iter().filter(|s| s.enabled && !s.name.trim().is_empty()) {
        let name = &server.name;
        args.push("-c".into());
        args.push(format!("mcp_servers.{name}.command={}", toml_string(&server.command)).into());
        if !server.args.is_empty() {
            let list = server.args.iter().map(|a| toml_string(a)).collect::<Vec<_>>().join(", ");
            args.push("-c".into());
            args.push(format!("mcp_servers.{name}.args=[{list}]").into());
        }
        for (key, value) in &server.env {
            args.push("-c".into());
            args.push(format!("mcp_servers.{name}.env.{key}={}", toml_string(value)).into());
        }
    }
    args
}

/// `value` as a quoted TOML basic string. JSON escapes newlines and other control characters the
/// same way; only DEL, which JSON leaves as it is and TOML does not allow, needs escaping on top.
fn toml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default().replace('\u{7f}', "\\u007f")
}

/// The images of a message: (file extension, bytes) each.
pub type PromptImages = Vec<(String, std::sync::Arc<[u8]>)>;

/// The prompt text and the images of a message. Files are listed under "Attached files:" with
/// their absolute paths (relative ones are taken from `cwd`), as for Claude. Errors with a
/// message for the user: a refused image, or nothing to send.
pub fn prompt_parts(prompt: &str, attachments: &[Attachment], cwd: &Path) -> Result<(String, PromptImages), String> {
    let mut files = Vec::new();
    let mut images = Vec::new();
    for attachment in attachments {
        match attachment {
            Attachment::File(path) => {
                let path = if path.is_absolute() { path.clone() } else { cwd.join(path) };
                files.push(path.display().to_string());
            }
            Attachment::Image { media_type, data, name } => {
                let shown = if name.is_empty() { "The image" } else { name.as_str() };
                if !IMAGE_MEDIA_TYPES.contains(&media_type.as_str()) {
                    return Err(format!("{shown} can not be attached: {media_type} is not supported (use PNG, JPEG, GIF or WebP)"));
                }
                if data.is_empty() {
                    return Err(format!("{shown} can not be attached: it is empty"));
                }
                if data.len() > MAX_IMAGE_BYTES {
                    return Err(format!(
                        "{shown} is too large to attach ({:.1} MB, the limit is {} MB per image)",
                        data.len() as f64 / 1024.0 / 1024.0,
                        MAX_IMAGE_BYTES / 1024 / 1024
                    ));
                }
                let extension = media_type.rsplit('/').next().unwrap_or("png").to_string();
                images.push((extension, data.clone()));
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
    if text.trim().is_empty() {
        if images.is_empty() {
            return Err("There is nothing to send: type a message or attach a file".to_string());
        }
        text = if images.len() == 1 { "See the attached image." } else { "See the attached images." }.to_string();
    }
    Ok((text, images))
}

// ---------------------------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------------------------

type Callback = Arc<dyn Fn(ClaudeEvent) + Send + Sync>;

/// A Codex conversation; [`crate::api::ClaudeSession`] wraps it. No process runs between turns:
/// each [`Session::send`] starts `codex exec`, which ends with the turn.
///
/// `on_event` is called on background threads, one call at a time and in order. Every turn
/// ends with `Done` (after an `Error` when it failed), also when the process died.
pub struct Session {
    shared: Arc<Shared>,
}

struct Shared {
    program: PathBuf,
    /// Arguments before those of [`build_args`]. Tests run a fake CLI as `sh <script>`.
    pre_args: Vec<OsString>,
    cwd: PathBuf,
    add_dirs: Vec<PathBuf>,
    /// Fixed for the session's whole life, like `add_dirs`: see
    /// [`ClaudeOptions::system_prompt_addition`]. `codex exec` has no system-prompt flag, so this
    /// is prepended to every turn's prompt text instead (see [`Session::send`]).
    system_prompt_addition: Option<String>,
    /// Fixed for the session's whole life, like `add_dirs`: see [`ClaudeOptions::mcp_servers`].
    mcp_servers: Vec<McpServerConfig>,
    stop_grace: Duration,
    on_event: Callback,
    state: Mutex<State>,
    /// Held while events are handed to `on_event`, so calls never overlap. Lock order: `emit`
    /// before `state`; `state` is never held during a callback.
    emit: Mutex<()>,
    first_id: OnceLock<String>,
}

struct State {
    launch: Launch,
    /// The thread to resume; `None` until the first turn reported it.
    thread_id: Option<String>,
    /// The running turn.
    turn: Option<Turn>,
    next_generation: u64,
    closed: bool,
}

struct Turn {
    generation: u64,
    pid: u32,
    child: Arc<Mutex<Option<Child>>>,
    /// `stop` was called.
    stopping: bool,
}

impl Session {
    /// Prepares a conversation in `cwd` (the ticket folder). Starts nothing: the CLI runs per
    /// turn. Errors when the CLI can not be found or the folder is gone. With `options.resume`,
    /// `SessionStarted` is emitted at once.
    pub fn start(cwd: &Path, options: &ClaudeOptions, on_event: impl Fn(ClaudeEvent) + Send + Sync + 'static) -> Result<Session, String> {
        let program = match &options.program {
            Some(program) => program.clone(),
            None => find_program().ok_or_else(|| NOT_FOUND.to_string())?,
        };
        Session::start_with(program, Vec::new(), STOP_GRACE, cwd, options, Arc::new(on_event))
    }

    fn start_with(
        program: PathBuf,
        pre_args: Vec<OsString>,
        stop_grace: Duration,
        cwd: &Path,
        options: &ClaudeOptions,
        on_event: Callback,
    ) -> Result<Session, String> {
        if !cwd.is_dir() {
            return Err(format!("Folder not found: {}", cwd.display()));
        }
        let resume = options.resume.clone().filter(|id| !id.trim().is_empty());
        let shared = Arc::new(Shared {
            program,
            pre_args,
            cwd: cwd.to_path_buf(),
            add_dirs: options.add_dirs.clone(),
            system_prompt_addition: options.system_prompt_addition.as_deref().map(str::trim).filter(|a| !a.is_empty()).map(String::from),
            mcp_servers: options.mcp_servers.clone(),
            stop_grace,
            on_event,
            state: Mutex::new(State {
                launch: Launch::from_options(options),
                thread_id: resume.clone(),
                turn: None,
                next_generation: 0,
                closed: false,
            }),
            emit: Mutex::new(()),
            first_id: OnceLock::new(),
        });
        if let Some(id) = resume {
            let _ = shared.first_id.set(id.clone());
            let _emit = lock(&shared.emit);
            (shared.on_event)(ClaudeEvent::SessionStarted { session_id: id, model: None });
        }
        Ok(Session { shared })
    }

    /// Starts a turn with this prompt. Returns once the CLI runs; the answer arrives through
    /// `on_event`. Fails, sending nothing, when an attachment is refused, a turn is still
    /// running, or the CLI can not be started.
    ///
    /// `codex exec` has no system-prompt flag: [`Shared::system_prompt_addition`], when set, is
    /// prepended to every turn's prompt (not just the first), since each turn is its own process.
    pub fn send(&self, prompt: &str, attachments: &[Attachment]) -> Result<(), String> {
        let prompt = match self.shared.system_prompt_addition.as_deref() {
            Some(addition) => format!("{addition}\n\n{prompt}"),
            None => prompt.to_string(),
        };
        let (text, images) = prompt_parts(&prompt, attachments, &self.shared.cwd)?;
        let mut state = lock(&self.shared.state);
        if state.closed {
            return Err("This Codex session was closed".to_string());
        }
        if state.turn.is_some() {
            return Err("Codex is still working on the previous prompt".to_string());
        }
        let scratch = if images.is_empty() { None } else { Some(write_images(&images)?) };
        let image_paths = scratch.as_ref().map(|(_, paths)| paths.clone()).unwrap_or_default();
        let scratch_dir = scratch.map(|(dir, _)| dir);
        let args = build_args(&state.launch, state.thread_id.as_deref(), &self.shared.add_dirs, &image_paths, &self.shared.mcp_servers);

        let mut command = crate::env::command(&self.shared.program);
        command
            .args(&self.shared.pre_args)
            .args(args)
            .current_dir(&self.shared.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .envs(crate::isolate::variables(&self.shared.cwd));
        crate::browser_shim::apply(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                remove_scratch(scratch_dir.as_deref());
                return Err(if e.kind() == std::io::ErrorKind::NotFound {
                    NOT_FOUND.to_string()
                } else {
                    format!("Could not start Codex ({}): {e}", self.shared.program.display())
                });
            }
        };
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            remove_scratch(scratch_dir.as_deref());
            return Err("Could not start Codex: no pipes to the process".to_string());
        };
        let stderr = child.stderr.take();

        state.next_generation += 1;
        let generation = state.next_generation;
        let pid = child.id();
        let child = Arc::new(Mutex::new(Some(child)));

        // The prompt is written on its own thread, so a long one can not block us.
        let _ = std::thread::Builder::new().name("codex-stdin".into()).spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
            let _ = stdin.flush();
        });
        let stderr_buffer = Arc::new(Mutex::new(Vec::new()));
        let stderr_thread = stderr.and_then(|stderr| {
            let buffer = stderr_buffer.clone();
            std::thread::Builder::new().name("codex-stderr".into()).spawn(move || collect_stderr(stderr, &buffer)).ok()
        });
        let shared = self.shared.clone();
        let for_reader = child.clone();
        let reader = std::thread::Builder::new().name("codex-stdout".into()).spawn(move || {
            read_stdout(&shared, generation, stdout, for_reader, stderr_buffer, stderr_thread, scratch_dir)
        });
        if let Err(e) = reader {
            if let Some(mut child) = lock(&child).take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(format!("Could not start Codex: {e}"));
        }
        // The reader waits for the state lock we hold, so it sees this turn.
        state.turn = Some(Turn { generation, pid, child, stopping: false });
        Ok(())
    }

    /// Chooses the model for the following turns; `None` is the CLI's default.
    pub fn set_model(&self, model: Option<String>) {
        lock(&self.shared.state).launch.model = clean_model(model.as_deref());
    }

    pub fn model(&self) -> Option<String> {
        lock(&self.shared.state).launch.model.clone()
    }

    /// Chooses the reasoning effort for the following turns; `None` is the CLI's default.
    pub fn set_effort(&self, effort: Option<String>) {
        lock(&self.shared.state).launch.effort = effort_arg(effort.as_deref()).map(String::from);
    }

    pub fn effort(&self) -> Option<String> {
        lock(&self.shared.state).launch.effort.clone()
    }

    /// Chooses the sandbox for the following turns, through [`sandbox_arg`].
    pub fn set_permission_mode(&self, mode: Option<String>) {
        lock(&self.shared.state).launch.sandbox = sandbox_arg(mode.as_deref()).to_string();
    }

    pub fn permission_mode(&self) -> String {
        lock(&self.shared.state).launch.sandbox.clone()
    }

    /// A no-op: Codex always runs with `approval_policy="never"` (see the module docs), so it
    /// never sends a `PermissionRequest` for this to answer. Exists only so
    /// [`crate::api::ClaudeSession`]'s `each!` macro has a matching method on every variant.
    pub fn respond_permission(&self, _request_id: &str, _allow: bool, _input: &Value) {}

    /// A no-op, like [`Self::respond_permission`]: Codex never asks questions.
    pub fn answer_questions(&self, _request_id: &str, _input: &Value, _answers: Option<&[(String, String)]>) {}

    /// Interrupts the running turn (SIGINT, then a kill after the grace time); a
    /// `Done { ok: false, .. }` follows. Does nothing when idle. Returns at once.
    pub fn stop(&self) {
        let (generation, pid) = {
            let mut state = lock(&self.shared.state);
            let Some(turn) = state.turn.as_mut().filter(|turn| !turn.stopping) else {
                return;
            };
            turn.stopping = true;
            (turn.generation, turn.pid)
        };
        let interrupted = signal(pid, "INT");
        let grace = if interrupted { self.shared.stop_grace } else { Duration::ZERO };
        let shared = self.shared.clone();
        let watchdog = std::thread::Builder::new().name("codex-stop".into()).spawn(move || {
            let deadline = Instant::now() + grace;
            loop {
                let child = {
                    let state = lock(&shared.state);
                    match state.turn.as_ref().filter(|turn| turn.generation == generation) {
                        Some(turn) => turn.child.clone(),
                        None => return,
                    }
                };
                if Instant::now() >= deadline {
                    // it had its chance to end politely
                    terminate(&child, Duration::ZERO, true);
                    // something it started may hold its output open: do not wait for that
                    shared.end_stopped_turn(generation);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        if watchdog.is_err() {
            let child = lock(&self.shared.state).turn.as_ref().map(|turn| turn.child.clone());
            if let Some(child) = child {
                terminate(&child, Duration::ZERO, true);
                self.shared.end_stopped_turn(generation);
            }
        }
    }

    /// Always false: no process outlives a turn, and the next `send` starts a new one.
    pub fn has_exited(&self) -> bool {
        false
    }

    /// The thread id, for `resume` next time; `None` until the first turn reported it.
    pub fn session_id(&self) -> Option<String> {
        self.shared.first_id.get().cloned()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let turn = {
            let mut state = lock(&self.shared.state);
            state.closed = true;
            state.turn.take()
        };
        if let Some(turn) = turn {
            terminate(&turn.child, TERM_GRACE, true);
        }
    }
}

impl Shared {
    /// Ends stopped turn `generation` if it still runs: the reader then finishes quietly.
    fn end_stopped_turn(&self, generation: u64) {
        let _emit = lock(&self.emit);
        {
            let mut state = lock(&self.state);
            if state.closed || state.turn.as_ref().map(|turn| turn.generation) != Some(generation) {
                return;
            }
            state.turn = None;
        }
        (self.on_event)(ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() });
    }

    /// Hands the events of one line of turn `generation` to the callback. False when that turn
    /// is no longer the running one (the rest of its output is dropped).
    fn dispatch(&self, generation: u64, events: Vec<ClaudeEvent>) -> bool {
        let _emit = lock(&self.emit);
        let mut out = Vec::with_capacity(events.len());
        {
            let mut state = lock(&self.state);
            if state.closed || state.turn.as_ref().map(|turn| turn.generation) != Some(generation) {
                return false;
            }
            let stopping = state.turn.as_ref().is_some_and(|turn| turn.stopping);
            for event in events {
                match event {
                    ClaudeEvent::SessionStarted { session_id, model } => {
                        // every resumed turn says the id again
                        if state.thread_id.as_deref() == Some(session_id.as_str()) && self.first_id.get().is_some() {
                            continue;
                        }
                        state.thread_id = Some(session_id.clone());
                        let _ = self.first_id.set(session_id.clone());
                        out.push(ClaudeEvent::SessionStarted { session_id, model });
                    }
                    ClaudeEvent::Done { ok, cost_usd, denied_tools } => {
                        // the turn is over for the user; the process ends on its own
                        state.turn = None;
                        out.push(ClaudeEvent::Done { ok: ok && !stopping, cost_usd, denied_tools });
                    }
                    ClaudeEvent::Error(_) if stopping => {}
                    other => out.push(other),
                }
            }
        }
        for event in out {
            (self.on_event)(event);
        }
        true
    }
}

/// The reader thread of one turn: parses stdout until it ends, reaps the process and, when the
/// output did not end the turn, ends it.
fn read_stdout(
    shared: &Arc<Shared>,
    generation: u64,
    stdout: ChildStdout,
    child: Arc<Mutex<Option<Child>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_thread: Option<JoinHandle<()>>,
    scratch: Option<PathBuf>,
) {
    let mut parser = Parser::default();
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    let mut current = true;
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let events = parser.line(&String::from_utf8_lossy(&line));
        if !events.is_empty() && !shared.dispatch(generation, events) {
            current = false;
            break;
        }
    }
    drop(reader);
    let status = reap(&child);
    if let Some(handle) = stderr_thread {
        join_within(handle, Duration::from_millis(500));
    }
    remove_scratch(scratch.as_deref());
    if !current {
        return;
    }

    let _emit = lock(&shared.emit);
    let stopping = {
        let mut state = lock(&shared.state);
        if state.closed || state.turn.as_ref().map(|turn| turn.generation) != Some(generation) {
            return; // ended by its output, or the session is gone
        }
        state.turn.take().is_some_and(|turn| turn.stopping)
    };
    if !stopping {
        let stderr_text = String::from_utf8_lossy(&lock(&stderr)).trim().to_string();
        let message = match (&parser.last_error, status) {
            (Some(error), _) => error.clone(),
            (None, _) if !stderr_text.is_empty() => stderr_text,
            (None, Some(status)) if status.success() => "Codex exited before the turn was finished".to_string(),
            (None, Some(status)) => format!("Codex exited unexpectedly ({status})"),
            (None, None) => "Codex exited unexpectedly".to_string(),
        };
        (shared.on_event)(ClaudeEvent::Error(message));
    }
    (shared.on_event)(ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() });
}

/// Waits a moment for the process to exit after its output ended, then kills it.
fn reap(child: &Mutex<Option<Child>>) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let mut guard = lock(child);
            let process = guard.as_mut()?;
            match process.try_wait() {
                Ok(Some(status)) => {
                    guard.take();
                    return Some(status);
                }
                Ok(None) if Instant::now() < deadline => {}
                _ => {
                    let _ = process.kill();
                    let status = process.wait().ok();
                    guard.take();
                    return status;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Writes the images of a message to a new folder in the temp dir, for `-i`.
fn write_images(images: &[(String, std::sync::Arc<[u8]>)]) -> Result<(PathBuf, Vec<PathBuf>), String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("tandom-codex-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not prepare the images: {e}"))?;
    let mut paths = Vec::new();
    for (ix, (extension, data)) in images.iter().enumerate() {
        let path = dir.join(format!("image-{}.{extension}", ix + 1));
        if let Err(e) = std::fs::write(&path, data) {
            remove_scratch(Some(&dir));
            return Err(format!("Could not prepare the images: {e}"));
        }
        paths.push(path);
    }
    Ok((dir, paths))
}

fn remove_scratch(dir: Option<&Path>) {
    if let Some(dir) = dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

// ---------------------------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------------------------

/// The Codex conversations held in folder `cwd`, newest first; see
/// [`crate::api::list_past_sessions`]. `sessions_dir` is `~/.codex/sessions`.
pub fn list_past_sessions_in(sessions_dir: &Path, cwd: &Path) -> Vec<PastSession> {
    let wanted = folder_forms(cwd);
    // A rollout of the folder names it in its first line, and a name survives the normalizing of
    // `cwd`: lines without one of the names are skipped before they are parsed.
    let names: Option<Vec<String>> = wanted
        .iter()
        .map(|form| form.file_name().and_then(|name| serde_json::to_string(&name.to_string_lossy()).ok()))
        .map(|quoted| quoted.map(|q| q.trim_matches('"').to_string()))
        .collect();
    let mut out: Vec<PastSession> = Vec::new();
    for path in rollout_files(sessions_dir) {
        let Some((id, folder)) = session_meta(&path, names.as_deref()) else {
            continue;
        };
        if !wanted.contains(&folder) || out.iter().any(|known| known.id == id) {
            continue;
        }
        let Some(first) = first_prompt(&path) else {
            continue;
        };
        let modified_unix = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let latest = crate::history::find_in_tail(&path, prompt_text);
        out.push(crate::history::past_session(Provider::Codex, id, &first, latest, modified_unix));
    }
    out.sort_by(|a, b| b.modified_unix.cmp(&a.modified_unix).then_with(|| a.id.cmp(&b.id)));
    out
}

/// What was said in Codex conversation `id`, oldest first, at most the newest
/// [`crate::history::TRANSCRIPT_ITEMS`]. Empty when it can not be read.
pub fn load_transcript_in(sessions_dir: &Path, id: &str) -> Vec<TranscriptItem> {
    // an id is part of a file name here: never let it walk out of the folder
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Vec::new();
    }
    let suffix = format!("-{id}.jsonl");
    let Some(file) = rollout_files(sessions_dir).into_iter().find(|path| {
        path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.ends_with(&suffix))
    }) else {
        return Vec::new();
    };
    if !std::fs::metadata(&file).is_ok_and(|m| m.len() <= TRANSCRIPT_BYTES) {
        return Vec::new();
    }
    let Ok(opened) = std::fs::File::open(&file) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut reader = BufReader::new(opened);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => transcript_items(&String::from_utf8_lossy(&line), &mut items),
        }
    }
    let keep = crate::history::TRANSCRIPT_ITEMS;
    if items.len() > keep {
        items.drain(..items.len() - keep);
    }
    items
}

/// The items of one rollout line.
fn transcript_items(line: &str, out: &mut Vec<TranscriptItem>) {
    let Some(item) = completed_item(line) else {
        return;
    };
    match str_field(&item, "type") {
        Some("UserMessage") => {
            let text = joined_text(&item, "text");
            if !text.trim().is_empty() {
                out.push(TranscriptItem::User(text.trim().to_string()));
            }
        }
        Some("AgentMessage") => {
            let text = joined_text(&item, "Text");
            if !text.trim().is_empty() {
                out.push(TranscriptItem::Assistant(text));
            }
        }
        Some("CommandExecution") => {
            let command = match item.get("command") {
                Some(Value::Array(parts)) => {
                    let parts: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
                    match parts.as_slice() {
                        [_, "-c" | "-lc", script] => script.to_string(),
                        _ => parts.join(" "),
                    }
                }
                Some(Value::String(command)) => shell_command(command),
                _ => String::new(),
            };
            let ok = item.get("exit_code").and_then(Value::as_i64) == Some(0);
            let output = str_field(&item, "aggregated_output").and_then(|text| capped(text, OUTPUT_CHARS));
            out.push(TranscriptItem::Tool { name: "Bash".to_string(), summary: one_line(&command, SUMMARY_CHARS), ok, detail: capped(&command, OUTPUT_CHARS), output });
        }
        Some("FileChange") => {
            let ok = str_field(&item, "status") == Some("completed");
            if let Some(changes) = item.get("changes").and_then(Value::as_object) {
                for (path, change) in changes {
                    let name = change_tool(str_field(change, "type"));
                    out.push(TranscriptItem::Tool { name: name.to_string(), summary: path.clone(), ok, detail: None, output: None });
                }
            }
        }
        _ => {}
    }
}

/// The item of an `event_msg` / `item_completed` line.
fn completed_item(line: &str) -> Option<Value> {
    let line = line.trim();
    // cheap test first: most lines are something else
    if !line.contains("\"item_completed\"") {
        return None;
    }
    let mut value = serde_json::from_str::<Value>(line).ok()?;
    if str_field(&value, "type") != Some("event_msg") {
        return None;
    }
    let payload = value.get_mut("payload")?;
    if str_field(payload, "type") != Some("item_completed") {
        return None;
    }
    payload.get_mut("item").map(Value::take)
}

/// The `text` of the content blocks of type `kind`, joined.
fn joined_text(item: &Value, kind: &str) -> String {
    item.get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| str_field(block, "type") == Some(kind))
                .filter_map(|block| str_field(block, "text"))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// How a folder can be written in `session_meta.cwd`: as given and by its real path.
fn folder_forms(cwd: &Path) -> Vec<PathBuf> {
    let mut forms = vec![crate::links::normalize(cwd)];
    if let Ok(real) = std::fs::canonicalize(cwd) {
        if !forms.contains(&real) {
            forms.push(real);
        }
    }
    forms
}

/// The rollout files of each of the conversations `ids`; one can have several.
pub(crate) fn session_files(sessions_dir: &Path, ids: &HashSet<String>) -> Vec<Vec<PathBuf>> {
    let mut found: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for path in rollout_files(sessions_dir) {
        if let Some((id, _)) = session_meta(&path, None).filter(|(id, _)| ids.contains(id)) {
            found.entry(id).or_default().push(path);
        }
    }
    found.into_values().collect()
}

/// Every `rollout-*.jsonl` under `dir` (`YYYY/MM/DD/…`), at most four levels deep.
fn rollout_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && depth > 0 {
                walk(&path, depth - 1, out);
            } else if kind.is_file() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("rollout-") && name.ends_with(".jsonl") {
                    out.push(path);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 4, &mut out);
    out
}

/// The thread id and folder of a rollout file, from its first line. With `names`, `None` without
/// parsing when the line holds none of them (as JSON text).
fn session_meta(path: &Path, names: Option<&[String]>) -> Option<(String, PathBuf)> {
    let file = std::fs::File::open(path).ok()?;
    let mut first = Vec::new();
    // the first line carries the base instructions: tens of KB, not more
    BufReader::new(file.take(4 * 1024 * 1024)).read_until(b'\n', &mut first).ok()?;
    if let Some(names) = names {
        if !names.iter().any(|name| first.windows(name.len().max(1)).any(|part| part == name.as_bytes())) {
            return None;
        }
    }
    let value = serde_json::from_slice::<Value>(&first).ok()?;
    if str_field(&value, "type") != Some("session_meta") {
        return None;
    }
    let payload = value.get("payload")?;
    let id = str_field(payload, "id").or_else(|| str_field(payload, "session_id"))?.trim().to_string();
    let cwd = str_field(payload, "cwd")?;
    (!id.is_empty()).then(|| (id, crate::links::normalize(Path::new(cwd))))
}

/// The first prompt of a rollout file; `None` when there is none in its first 400 lines.
fn first_prompt(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    for _ in 0..400 {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        if let Some(text) = prompt_text(&String::from_utf8_lossy(&line)) {
            return Some(text);
        }
    }
    None
}

/// The prompt in one rollout line, when it is one.
fn prompt_text(line: &str) -> Option<String> {
    let mut found = Vec::new();
    transcript_items(line, &mut found);
    match found.into_iter().next() {
        Some(TranscriptItem::User(text)) => Some(text),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::mpsc;

    // Lines as codex-cli 0.177.4 printed them (see the module docs).
    const RUN: &str = r#"{"type":"thread.started","thread_id":"01a28593-b11d-78f2-9c11-d96984d384d4"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"I’ll read `a.txt` and then run `ls` in the workspace.","phase":"commentary"}}
{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"/bin/zsh -lc 'cat a.txt'","aggregated_output":"","exit_code":null,"status":"in_progress"}}
{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"/bin/zsh -lc 'cat a.txt'","aggregated_output":"hello\n","exit_code":0,"status":"completed"}}
{"type":"item.started","item":{"id":"item_2","type":"command_execution","command":"/bin/zsh -lc ls","aggregated_output":"","exit_code":null,"status":"in_progress"}}
{"type":"item.completed","item":{"id":"item_2","type":"command_execution","command":"/bin/zsh -lc ls","aggregated_output":"a.txt\n","exit_code":1,"status":"failed"}}
{"type":"item.started","item":{"id":"item_3","type":"file_change","changes":[{"path":"/private/tmp/codex-probe/b.txt","kind":"add"},{"path":"/private/tmp/codex-probe/a.txt","kind":"update"}],"status":"in_progress"}}
{"type":"item.completed","item":{"id":"item_3","type":"file_change","changes":[{"path":"/private/tmp/codex-probe/b.txt","kind":"add"},{"path":"/private/tmp/codex-probe/a.txt","kind":"update"}],"status":"completed"}}
{"type":"item.completed","item":{"id":"item_4","type":"agent_message","text":"hello","phase":"final_answer"}}
{"type":"turn.completed","usage":{"input_tokens":39053,"cached_input_tokens":25950,"output_tokens":121,"reasoning_output_tokens":0}}"#;

    fn parse_all(text: &str) -> Vec<ClaudeEvent> {
        let mut parser = Parser::default();
        text.lines().flat_map(|line| parser.line(line)).collect()
    }

    fn tool(name: &str, summary: &str) -> ClaudeEvent {
        // the commands of these tests are short: opened, the row shows the same
        let detail = (name == "Bash").then(|| summary.to_string());
        ClaudeEvent::ToolUse { name: name.into(), summary: summary.into(), id: None, parent: None, lines: None, detail }
    }

    // The published shape of the item; no run printed one (see `crate::todos`).
    #[test]
    fn a_todo_list_item_gives_the_whole_list() {
        use crate::todos::{Todo, TodoStatus, TodoStep};
        let todo = |text: &str, status| Todo { id: None, text: text.into(), active: None, status };
        let mut parser = Parser::default();
        let started = r#"{"type":"item.started","item":{"id":"item_1","type":"todo_list","items":[{"text":"Alpha step","completed":false},{"text":"Beta step","completed":false}]}}"#;
        assert_eq!(parser.line(started), vec![ClaudeEvent::Todo(TodoStep::Replace(vec![todo("Alpha step", TodoStatus::Pending), todo("Beta step", TodoStatus::Pending)]))]);
        let done = vec![ClaudeEvent::Todo(TodoStep::Replace(vec![todo("Alpha step", TodoStatus::Completed), todo("Beta step", TodoStatus::Pending)]))];
        let updated = r#"{"type":"item.updated","item":{"id":"item_1","type":"todo_list","items":[{"text":"Alpha step","completed":true},{"text":"Beta step","completed":false}]}}"#;
        assert_eq!(parser.line(updated), done);
        // no tool row was opened for it, so its end gives no result either
        assert_eq!(parser.line(&updated.replace("item.updated", "item.completed")), done);
        assert_eq!(parser.line(r#"{"type":"item.updated","item":{"id":"c","type":"command_execution","command":"ls"}}"#), Vec::new());
    }

    #[test]
    fn parses_a_turn() {
        assert_eq!(
            parse_all(RUN),
            vec![
                ClaudeEvent::SessionStarted { session_id: "01a28593-b11d-78f2-9c11-d96984d384d4".into(), model: None },
                ClaudeEvent::Text("I’ll read `a.txt` and then run `ls` in the workspace.".into()),
                tool("Bash", "cat a.txt"),
                ClaudeEvent::ToolResult { ok: true, server_url: None, reason: None, output: Some("hello".into()), id: None },
                tool("Bash", "ls"),
                ClaudeEvent::ToolResult { ok: false, server_url: None, reason: None, output: Some("a.txt".into()), id: None },
                tool("Write", "/private/tmp/codex-probe/b.txt"),
                tool("Edit", "/private/tmp/codex-probe/a.txt"),
                ClaudeEvent::ToolResult { ok: true, server_url: None, reason: None, output: None, id: None },
                ClaudeEvent::ToolResult { ok: true, server_url: None, reason: None, output: None, id: None },
                ClaudeEvent::Text("hello".into()),
                ClaudeEvent::Usage { message_id: None, input: 39053, output: 121 },
                ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() },
            ]
        );
    }

    #[test]
    fn failed_turns_and_odd_lines() {
        let refused = r#"{"type":"thread.started","thread_id":"t1"}
{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Model metadata for `bogus-model` not found. Defaulting to fallback metadata; this can degrade performance and cause issues."}}
{"type":"turn.started"}
{"type":"error","message":"The 'bogus-model' model is not supported when using Codex with a ChatGPT account."}
{"type":"turn.failed","error":{"message":"The 'bogus-model' model is not supported when using Codex with a ChatGPT account."}}"#;
        let message = "The 'bogus-model' model is not supported when using Codex with a ChatGPT account.";
        assert_eq!(
            parse_all(refused),
            vec![
                ClaudeEvent::SessionStarted { session_id: "t1".into(), model: None },
                ClaudeEvent::Error(message.into()),
                ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() },
            ]
        );
        let mut parser = Parser::default();
        for odd in ["", "not json", "{}", r#"{"type":"item.completed"}"#, r#"{"type":"thread.started","thread_id":""}"#] {
            assert!(parser.line(odd).is_empty(), "{odd}");
        }
        // a tool item that only completes still gets its row
        let late = r#"{"type":"item.completed","item":{"id":"x","type":"file_change","changes":[{"path":"/a","kind":"delete"}],"status":"failed"}}"#;
        assert_eq!(parser.line(late), vec![tool("Delete", "/a"), ClaudeEvent::ToolResult { ok: false, server_url: None, reason: None, output: None, id: None }]);
        let search = r#"{"type":"item.started","item":{"id":"w","type":"web_search","query":"rust  gpui"}}"#;
        assert_eq!(parser.line(search), vec![tool("WebSearch", "rust gpui")]);
        let mcp = r#"{"type":"item.started","item":{"id":"m","type":"mcp_tool_call","server":"docs","tool":"search","status":"in_progress"}}"#;
        assert_eq!(parser.line(mcp), vec![tool("mcp__docs__search", "")]);
    }

    #[test]
    fn a_command_that_starts_a_dev_server() {
        let mut parser = Parser::default();
        parser.line(r#"{"type":"item.started","item":{"id":"c","type":"command_execution","command":"/bin/zsh -lc 'npm run dev'","status":"in_progress"}}"#);
        let done = r#"{"type":"item.completed","item":{"id":"c","type":"command_execution","command":"/bin/zsh -lc 'npm run dev'","aggregated_output":"  VITE v5.0.0  ready in 300 ms\n\n  ➜  Local:   http://localhost:5173/\n","exit_code":0,"status":"completed"}}"#;
        assert_eq!(parser.line(done), vec![ClaudeEvent::ToolResult { ok: true, server_url: Some("http://localhost:5173/".into()), reason: None, output: Some("  VITE v5.0.0  ready in 300 ms\n\n  ➜  Local:   http://localhost:5173/".into()), id: None }]);
    }

    // The published shape of the item; no run printed one.
    #[test]
    fn an_mcp_call_keeps_its_input_and_result() {
        let mut parser = Parser::default();
        let started = r#"{"type":"item.started","item":{"id":"m","type":"mcp_tool_call","server":"docs","tool":"search","arguments":{"query":"gpui"},"status":"in_progress"}}"#;
        assert!(matches!(&parser.line(started)[0], ClaudeEvent::ToolUse { detail: Some(detail), .. } if detail == "query: gpui"));
        let done = r#"{"type":"item.completed","item":{"id":"m","type":"mcp_tool_call","server":"docs","tool":"search","result":{"content":[{"type":"text","text":"2 pages"}]},"error":null,"status":"completed"}}"#;
        assert!(matches!(&parser.line(done)[0], ClaudeEvent::ToolResult { ok: true, output: Some(output), .. } if output == "2 pages"));
        let failed = r#"{"type":"item.completed","item":{"id":"n","type":"mcp_tool_call","server":"docs","tool":"search","result":null,"error":{"message":"no server"},"status":"failed"}}"#;
        assert!(matches!(&parser.line(failed)[1], ClaudeEvent::ToolResult { ok: false, output: Some(output), .. } if output == "no server"));
    }

    #[test]
    fn shell_commands() {
        assert_eq!(shell_command("/bin/zsh -lc 'cat a.txt'"), "cat a.txt");
        assert_eq!(shell_command("/bin/zsh -lc ls"), "ls");
        assert_eq!(shell_command(r#"/bin/zsh -lc "printf '\\nworld\\n' >> a.txt""#), r"printf '\nworld\n' >> a.txt");
        assert_eq!(shell_command(r"bash -c 'echo '\''hi'\'''"), "echo 'hi'");
        assert_eq!(shell_command("npm test"), "npm test");
        assert_eq!(shell_command("/usr/bin/env -lc x"), "/usr/bin/env -lc x");
    }

    #[test]
    fn arguments() {
        let launch = Launch { model: Some("gpt-6-luna".into()), effort: Some("High".into()), sandbox: "workspace-write".into() };
        let args = build_args(&launch, Some("t1"), &[PathBuf::from("/p/main/frontend")], &[PathBuf::from("/tmp/i.png")], &[]);
        let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            args,
            [
                "exec", "-i", "/tmp/i.png", "--json", "--skip-git-repo-check", "-c", "approval_policy=\"never\"", "-s",
                "workspace-write", "-m", "gpt-6-luna", "-c", "model_reasoning_effort=\"high\"", "--add-dir",
                "/p/main/frontend", "resume", "t1", "-",
            ]
        );
        // unknown sandbox and effort fall back; add-dir only means something with workspace-write
        let odd = Launch { model: Some("  ".into()), effort: Some("huge".into()), sandbox: "nope".into() };
        let args: Vec<String> = build_args(&odd, None, &[], &[], &[]).iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args.join(" "), "exec --json --skip-git-repo-check -c approval_policy=\"never\" -s workspace-write -");
        let read_only = Launch { sandbox: "read-only".into(), ..Launch::default() };
        let args = build_args(&read_only, None, &[PathBuf::from("/x")], &[], &[]);
        assert!(!args.iter().any(|a| a == "--add-dir"));
        assert_eq!(sandbox_arg(Some(" danger-full-access ")), FULL_ACCESS_MODE);
        assert_eq!(["read-only", "workspace-write", FULL_ACCESS_MODE].map(own_tools_access), [Access::Look, Access::NoCommands, Access::All]);
    }

    #[test]
    fn mcp_servers_become_c_overrides() {
        let server = McpServerConfig {
            name: "docs".into(),
            command: "npx".into(),
            args: vec!["-y".into(), "docs-mcp".into()],
            env: BTreeMap::from([("API_KEY".to_string(), "x".to_string())]),
            enabled: true,
        };
        let args: Vec<String> = build_args(&Launch::default(), None, &[], &[], std::slice::from_ref(&server))
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.windows(2).any(|w| w == ["-c", "mcp_servers.docs.command=\"npx\""]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["-c", "mcp_servers.docs.args=[\"-y\", \"docs-mcp\"]"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["-c", "mcp_servers.docs.env.API_KEY=\"x\""]), "{args:?}");

        // newlines, quotes, backslashes and control characters stay one valid TOML string
        assert_eq!(toml_string("a\nb\"c\\d\te\u{1}\u{7f}"), r#""a\nb\"c\\d\te\u0001\u007f""#);

        // a disabled server adds no overrides at all
        let disabled = McpServerConfig { enabled: false, ..server };
        let args = build_args(&Launch::default(), None, &[], &[], &[disabled]);
        assert!(!args.iter().any(|a| a.to_string_lossy().contains("mcp_servers")));
    }

    #[test]
    fn prompts() {
        let cwd = Path::new("/p/T-1");
        let (text, images) = prompt_parts("Fix it", &[Attachment::File("backend/a.php".into())], cwd).unwrap();
        assert_eq!(text, "Fix it\n\nAttached files:\n- /p/T-1/backend/a.php");
        assert!(images.is_empty());
        let png = Attachment::Image { media_type: "image/png".into(), data: vec![1, 2, 3].into(), name: "s.png".into() };
        let (text, images) = prompt_parts("  ", &[png], cwd).unwrap();
        assert_eq!((text.as_str(), images.len(), images[0].0.as_str()), ("See the attached image.", 1, "png"));
        assert!(prompt_parts(" ", &[], cwd).is_err());
        let tiff = Attachment::Image { media_type: "image/tiff".into(), data: vec![1].into(), name: "t.tiff".into() };
        assert!(prompt_parts("x", &[tiff], cwd).unwrap_err().contains("not supported"));
    }

    #[test]
    fn models_cache() {
        let cache = r#"{"models":[
            {"slug":"gpt-reserve","display_name":"GPT-Reserve","visibility":"hide","priority":1},
            {"slug":"gpt-5.6-luna","display_name":"GPT-5.6-Luna","visibility":"list","priority":4},
            {"slug":"gpt-6-luna","display_name":"GPT-6-Luna","visibility":"list","priority":2},
            {"slug":"bare","visibility":"list"}]}"#;
        assert_eq!(
            models_from_cache(cache),
            vec![
                ("gpt-6-luna".to_string(), "GPT-6-Luna".to_string()),
                ("gpt-5.6-luna".to_string(), "GPT-5.6-Luna".to_string()),
                ("bare".to_string(), "bare".to_string()),
            ]
        );
        assert!(models_from_cache("nope").is_empty());
    }

    fn rollout(cwd: &Path, id: &str) -> String {
        let meta = serde_json::json!({"timestamp":"t","type":"session_meta","payload":{"id":id,"session_id":id,"cwd":cwd,"base_instructions":{"text":"You are Codex"}}});
        let lines = [
            meta.to_string(),
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#.to_string(),
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"local_image","path":"/tmp/red.png"},{"type":"text","text":"Read a.txt and tell me\nits content\n"}]}}}"#.to_string(),
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"item_completed"}]}}"#.to_string(),
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","command":["/bin/zsh","-lc","cat a.txt"],"aggregated_output":"red\n","exit_code":0,"status":"completed"}}}"#.to_string(),
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"FileChange","changes":{"/p/b.txt":{"type":"add","content":"red\n"}},"status":"completed"}}}"#.to_string(),
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","content":[{"type":"Text","text":"hello"}],"phase":"final_answer"}}}"#.to_string(),
        ];
        lines.join("\n") + "\n"
    }

    #[test]
    fn history() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = tmp.path().join("sessions");
        let day = sessions.join("2026/12/17");
        std::fs::create_dir_all(&day).unwrap();
        let ticket = tmp.path().join("T-1");
        std::fs::create_dir_all(&ticket).unwrap();
        let real = std::fs::canonicalize(&ticket).unwrap();
        std::fs::write(day.join("rollout-2026-12-17T20-56-19-aaa-1.jsonl"), rollout(&real, "aaa-1")).unwrap();
        std::fs::write(day.join("rollout-2026-12-17T20-57-19-bbb-2.jsonl"), rollout(Path::new("/elsewhere"), "bbb-2")).unwrap();
        std::fs::write(day.join("notes.txt"), "x").unwrap();

        let found = list_past_sessions_in(&sessions, &ticket);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].id.as_str(), found[0].title.as_str()), ("aaa-1", "Read a.txt and tell me its content"));
        assert_eq!(found[0].provider, Provider::Codex);
        assert_eq!(found[0].last_prompt, None);

        assert_eq!(
            load_transcript_in(&sessions, "aaa-1"),
            vec![
                TranscriptItem::User("Read a.txt and tell me\nits content".into()),
                TranscriptItem::Tool { name: "Bash".into(), summary: "cat a.txt".into(), ok: true, detail: Some("cat a.txt".into()), output: Some("red".into()) },
                TranscriptItem::Tool { name: "Write".into(), summary: "/p/b.txt".into(), ok: true, detail: None, output: None },
                TranscriptItem::Assistant("hello".into()),
            ]
        );
        assert!(load_transcript_in(&sessions, "../x").is_empty());
        assert!(load_transcript_in(&sessions, "zzz").is_empty());
        assert!(list_past_sessions_in(&tmp.path().join("none"), &ticket).is_empty());

        // a name JSON escapes is still found by the quick check, also through a link
        let odd = tmp.path().join("T \"2\" é");
        std::fs::create_dir_all(&odd).unwrap();
        let real_odd = std::fs::canonicalize(&odd).unwrap();
        std::fs::write(day.join("rollout-2026-12-17T20-58-19-ccc-3.jsonl"), rollout(&real_odd, "ccc-3")).unwrap();
        let link = tmp.path().join("odd-link");
        std::os::unix::fs::symlink(&odd, &link).unwrap();
        for folder in [&odd, &link] {
            let found = list_past_sessions_in(&sessions, folder);
            assert_eq!(found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["ccc-3"], "{}", folder.display());
        }
    }

    // -- session, against a fake CLI ---------------------------------------------------------

    /// A session running `sh -c <script>` instead of codex; the script sees the arguments.
    fn fake(script: &str, cwd: &Path, options: &ClaudeOptions) -> (Session, mpsc::Receiver<ClaudeEvent>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let session = Session::start_with(
            PathBuf::from("/bin/sh"),
            vec!["-c".into(), script.into(), "fake-codex".into()],
            Duration::from_millis(300),
            cwd,
            options,
            Arc::new(move |event| {
                let _ = lock(&tx).send(event);
            }),
        )
        .unwrap();
        (session, rx)
    }

    /// Events until (and with) the next `Done`.
    fn turn(rx: &mpsc::Receiver<ClaudeEvent>) -> Vec<ClaudeEvent> {
        let mut out = Vec::new();
        loop {
            let event = rx.recv_timeout(Duration::from_secs(10)).expect("an event");
            let done = matches!(event, ClaudeEvent::Done { .. });
            out.push(event);
            if done {
                return out;
            }
        }
    }

    #[test]
    fn turns_resume_the_thread() {
        let tmp = tempfile::tempdir().unwrap();
        // prints the prompt and whether it was asked to resume
        let script = r#"prompt=$(cat); resumed=no; for a in "$@"; do [ "$a" = resume ] && resumed=yes; done
printf '{"type":"thread.started","thread_id":"th-1"}\n'
printf '{"type":"item.completed","item":{"id":"i","type":"agent_message","text":"%s resumed=%s"}}\n' "$prompt" "$resumed"
printf '{"type":"turn.completed","usage":{}}\n'"#;
        let (session, rx) = fake(script, tmp.path(), &ClaudeOptions::default());
        session.send("one", &[]).unwrap();
        assert_eq!(
            turn(&rx),
            vec![
                ClaudeEvent::SessionStarted { session_id: "th-1".into(), model: None },
                ClaudeEvent::Text("one resumed=no".into()),
                ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() },
            ]
        );
        assert_eq!(session.session_id().as_deref(), Some("th-1"));
        // the id is not news the second time
        let sent = Instant::now();
        loop {
            match session.send("two", &[]) {
                Ok(()) => break,
                // the first process may still be on its way out
                Err(_) if sent.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(
            turn(&rx),
            vec![ClaudeEvent::Text("two resumed=yes".into()), ClaudeEvent::Done { ok: true, cost_usd: None, denied_tools: Vec::new() }]
        );
    }

    #[test]
    fn a_crash_and_a_stop_end_the_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let (session, rx) = fake("cat >/dev/null; echo 'Error: thread/resume failed' >&2; exit 1", tmp.path(), &ClaudeOptions::default());
        session.send("x", &[]).unwrap();
        assert_eq!(
            turn(&rx),
            vec![
                ClaudeEvent::Error("Error: thread/resume failed".into()),
                ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() },
            ]
        );

        // a CLI that ignores SIGINT is killed after the grace time
        // (the `sleep` keeps the output open after the shell is killed)
        let script = r#"trap '' INT; cat >/dev/null; printf '{"type":"thread.started","thread_id":"th-2"}\n'; sleep 5"#;
        let resume = ClaudeOptions { resume: Some("th-2".into()), ..ClaudeOptions::default() };
        let (session, rx) = fake(script, tmp.path(), &resume);
        assert_eq!(rx.recv().unwrap(), ClaudeEvent::SessionStarted { session_id: "th-2".into(), model: None });
        session.send("x", &[]).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let asked = Instant::now();
        session.stop();
        assert_eq!(turn(&rx), vec![ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() }]);
        assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    }

    #[test]
    fn a_stop_also_ends_what_the_cli_started() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("grandchild.pid");
        // like codex on a first turn: ignores INT and TERM, and its command runs in the
        // background (it would outlive the CLI)
        let script = format!(
            r#"trap '' INT TERM; cat >/dev/null; sleep 30 & echo $! > '{}'; wait"#,
            marker.display()
        );
        let (session, rx) = fake(&script, tmp.path(), &ClaudeOptions::default());
        session.send("x", &[]).unwrap();
        let started = Instant::now();
        while !marker.exists() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(100));
        let grandchild: u32 = std::fs::read_to_string(&marker).unwrap().trim().parse().unwrap();
        assert!(crate::proc::alive(grandchild));
        session.stop();
        assert_eq!(turn(&rx), vec![ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() }]);
        let deadline = Instant::now() + Duration::from_secs(3);
        while crate::proc::alive(grandchild) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!crate::proc::alive(grandchild), "the command the CLI started is still running");
    }

    #[test]
    fn missing_program_and_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let gone = tmp.path().join("gone");
        let options = ClaudeOptions::default();
        assert!(Session::start_with(PathBuf::from("/bin/sh"), Vec::new(), STOP_GRACE, &gone, &options, Arc::new(|_| {})).is_err());
        let session = Session::start_with(tmp.path().join("no-codex"), Vec::new(), STOP_GRACE, tmp.path(), &options, Arc::new(|_| {})).unwrap();
        assert_eq!(session.send("x", &[]).unwrap_err(), NOT_FOUND);
    }
}
