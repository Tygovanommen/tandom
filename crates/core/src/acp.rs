//! Every agent that speaks the Agent Client Protocol (<https://agentclientprotocol.com>, version
//! 1): one client for all of them, giving the same [`ClaudeEvent`]s as a Claude session. JSON-RPC
//! lines over the CLI's stdin and stdout; one process per conversation, started with the first
//! prompt and kept for the next ones.
//!
//! What differs between the agents is a row in [`AGENTS`]: the program, how it is started and what
//! it calls its modes. Nothing else in here may ask which agent it talks to. To add one: a row
//! here and a [`Provider`].
//!
//! # Permissions
//!
//! The agent runs in its asking mode and Tandom answers ([`decide`]), so that "Accept edits" and
//! "Full access" mean the same with every agent. "Plan only" is the agent's own plan mode, and
//! what it still asks for then is refused.
//!
//! # What was checked, and against what
//!
//! On 2026-12-24 with Copilot CLI 1.0.129 (`copilot --acp`) and Kimi Code 2.11.0 (`kimi acp`),
//! both against a pretend model on this computer (no account): `initialize`, `session/new`,
//! `session/prompt`, commands, new files, MCP calls, permission requests, `session/list`,
//! `session/load`; Kimi's task list (`plan`) and questions. Antigravity CLI 1.6.2 (`agy acp`):
//! only `initialize`, `session/new` and `session/list`, with a made-up API key.
//!
//! - Without a sign-in `session/new` fails with code -32000, "Authentication required".
//! - A tool call may start without its input: Kimi gives it as JSON text in `content` first.
//! - Kimi's questions are permission requests with an `allow_once` option per answer.
//! - Copilot has no `session/resume`: `session/load` does it, and repeats the conversation.
//!
//! Not checked: any of the three with a real account, and how Antigravity names its tool calls.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent::{clean_model, Attachment, ClaudeEvent, ClaudeOptions, ModelChoice, PastSession, Provider, Question, QuestionOption, TranscriptItem};
use crate::claude::{line_writer, tool_detail, tool_line_counts, tool_summary, OUTPUT_CHARS};
use crate::proc::{collect_stderr, join_within, lock, terminate, TERM_GRACE};
use crate::state::McpServerConfig;
use crate::text::{capped, one_line, str_field};
use crate::todos::{Todo, TodoStatus, TodoStep};

/// What Tandom has to know about an agent to talk to it.
pub struct Agent {
    pub provider: Provider,
    /// The program's name on the PATH.
    pub program: &'static str,
    /// What makes it speak the protocol.
    args: &'static [&'static str],
    /// The flag for another folder to work in, for a CLI that does not take them in the protocol.
    dir_flag: Option<&'static str>,
    /// Its mode that asks before it acts.
    ask_mode: &'static str,
    /// Its mode that only plans.
    plan_mode: &'static str,
    /// Another option that has to have this value for it to ask at all.
    ask_option: Option<(&'static str, &'static str)>,
}

pub const AGENTS: [Agent; 3] = [
    Agent {
        provider: Provider::Copilot,
        program: "copilot",
        args: &["--acp"],
        dir_flag: Some("--add-dir"),
        ask_mode: "agent",
        plan_mode: "plan",
        ask_option: Some(("allow_all", "off")),
    },
    Agent { provider: Provider::Kimi, program: "kimi", args: &["acp"], dir_flag: None, ask_mode: "default", plan_mode: "plan", ask_option: None },
    Agent { provider: Provider::Antigravity, program: "agy", args: &["acp"], dir_flag: None, ask_mode: "default", plan_mode: "plan", ask_option: None },
];

/// The row of `provider`; `None` for an agent with a module of its own.
pub fn agent(provider: Provider) -> Option<&'static Agent> {
    AGENTS.iter().find(|agent| agent.provider == provider)
}

/// The permission modes, the same for every agent here. Not the ids of Claude's or Codex's: the
/// app looks a mode's name up by its id alone.
pub const ASK_MODE: &str = "ask";
pub const EDITS_MODE: &str = "allow-edits";
pub const PLAN_MODE: &str = "plan-only";
pub const FULL_ACCESS_MODE: &str = "allow-all";
const MODES: [&str; 4] = [EDITS_MODE, ASK_MODE, PLAN_MODE, FULL_ACCESS_MODE];

/// The mode used when none, or an unknown one, is given.
pub const DEFAULT_MODE: &str = EDITS_MODE;

fn mode_arg(mode: Option<&str>) -> &'static str {
    let mode = mode.map(str::trim).unwrap_or_default();
    MODES.into_iter().find(|known| *known == mode).unwrap_or(DEFAULT_MODE)
}

/// How long an agent gets to start, and to open a conversation (it starts its MCP servers then).
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// How long looking something up may take (models, history).
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a turn that was stopped may take to end before the process is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long the models an agent listed count as fresh.
const FRESH: Duration = Duration::from_secs(10 * 60);
/// JSON-RPC's code for a request the other side does not know.
const UNKNOWN_METHOD: i64 = -32601;
/// The protocol's code for "Authentication required".
const NOT_SIGNED_IN: i64 = -32000;

/// How Antigravity (1.6.2) starts the message that says a turn failed; it then ends it as a good one.
const FAILURE: &str = "⚠ agent executor error:";

/// Around the instructions sent along with a prompt, so that the history can leave them out.
const INSTRUCTIONS: (&str, &str) = ("<tandom-instructions>", "</tandom-instructions>");

// ---------------------------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------------------------

/// What the agent sends on its own: a request (with its id, to be answered) or a notification.
type OnMessage = Box<dyn Fn(&Connection, &str, Option<&Value>, &Value) + Send>;

/// A running agent.
struct Connection {
    name: &'static str,
    sign_in: &'static str,
    child: Arc<Mutex<Option<Child>>>,
    lines: Mutex<Option<Sender<String>>>,
    waiting: Mutex<Waiting>,
    stderr: Arc<Mutex<Vec<u8>>>,
    /// `agentCapabilities` of its answer to `initialize`.
    capabilities: OnceLock<Value>,
}

#[derive(Default)]
struct Waiting {
    next: u64,
    calls: HashMap<u64, Sender<Result<Value, String>>>,
    closed: bool,
}

impl Connection {
    /// *blocking*. Starts `agent` in `cwd` and says hello.
    fn open(agent: &Agent, program: Option<&Path>, cwd: &Path, add_dirs: &[PathBuf], on_message: OnMessage) -> Result<Arc<Connection>, String> {
        let name = agent.provider.cli_name();
        let program = match program {
            Some(program) => program.to_path_buf(),
            None => agent.provider.find_program().ok_or_else(|| agent.provider.not_found())?,
        };
        let mut args: Vec<OsString> = agent.args.iter().map(OsString::from).collect();
        for dir in add_dirs.iter().filter(|_| agent.dir_flag.is_some()) {
            args.extend(agent.dir_flag.map(OsString::from));
            args.push(dir.into());
        }
        let mut command = crate::env::command(&program);
        command.args(args).current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).envs(crate::isolate::variables(cwd));
        crate::browser_shim::apply(&mut command);
        let failed = |why: String| format!("Could not start {name} ({}): {why}", program.display());
        let mut child = command.spawn().map_err(|e| failed(e.to_string()))?;
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let child = Arc::new(Mutex::new(Some(child)));
        let (Some(stdin), Some(stdout), Some(stderr)) = pipes else {
            terminate(&child, Duration::ZERO, true);
            return Err(failed("no pipes to the process".into()));
        };
        let connection = Arc::new(Connection {
            name,
            sign_in: agent.provider.sign_in_hint(),
            child,
            lines: Mutex::new(None),
            waiting: Mutex::default(),
            stderr: Arc::default(),
            capabilities: OnceLock::new(),
        });
        let start = || -> std::io::Result<()> {
            *lock(&connection.lines) = Some(line_writer(stdin)?);
            let buffer = connection.stderr.clone();
            let errors = std::thread::Builder::new().name("acp-stderr".into()).spawn(move || collect_stderr(stderr, &buffer))?;
            let reading = connection.clone();
            std::thread::Builder::new().name("acp-stdout".into()).spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = Vec::new();
                while matches!(reader.read_until(b'\n', &mut line), Ok(read) if read > 0) {
                    reading.read_line(&String::from_utf8_lossy(&line), &on_message);
                    line.clear();
                }
                // what it said on its way out belongs in the error
                join_within(errors, Duration::from_millis(500));
                let mut waiting = lock(&reading.waiting);
                waiting.closed = true;
                waiting.calls.clear();
            })?;
            Ok(())
        };
        if let Err(e) = start() {
            connection.close();
            return Err(failed(e.to_string()));
        }
        let hello = json!({
            "protocolVersion": 1,
            // it reads, writes and runs by itself, as in a terminal
            "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
            "clientInfo": { "name": "tandom", "title": "Tandom", "version": crate::update::CURRENT },
        });
        match connection.request("initialize", hello, Some(START_TIMEOUT)) {
            Ok(answer) => {
                let _ = connection.capabilities.set(answer.get("agentCapabilities").cloned().unwrap_or_default());
                Ok(connection)
            }
            Err(e) => {
                connection.close();
                Err(e)
            }
        }
    }

    fn read_line(&self, line: &str, on_message: &OnMessage) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return; // a CLI that logs to stdout
        };
        if let Some(method) = str_field(&message, "method") {
            on_message(self, method, message.get("id"), message.get("params").unwrap_or(&Value::Null));
            return;
        }
        let Some(call) = message.get("id").and_then(Value::as_u64).and_then(|id| lock(&self.waiting).calls.remove(&id)) else {
            return;
        };
        let _ = call.send(match message.get("error") {
            Some(error) => Err(self.error_text(error)),
            None => Ok(message.get("result").cloned().unwrap_or_default()),
        });
    }

    fn error_text(&self, error: &Value) -> String {
        let text = str_field(error, "message").unwrap_or("it gave an error without a message");
        if error.get("code").and_then(Value::as_i64) == Some(NOT_SIGNED_IN) && text.to_ascii_lowercase().contains("authentication") {
            return format!("{} is not logged in. {}", self.name, self.sign_in);
        }
        // the message is often only "Internal error"
        let detail = error.get("data").and_then(|data| str_field(data, "message").or_else(|| str_field(data, "details")).or(data.as_str()));
        match detail.filter(|detail| !text.contains(detail)) {
            Some(detail) => format!("{text}: {detail}"),
            None => text.to_string(),
        }
    }

    fn write(&self, message: Value) -> bool {
        lock(&self.lines).as_ref().is_some_and(|lines| lines.send(message.to_string()).is_ok())
    }

    /// *blocking*. The answer to a request; without a `timeout` it waits for as long as the agent runs.
    fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, String> {
        let (sender, answer) = channel();
        let id = {
            let mut waiting = lock(&self.waiting);
            if waiting.closed {
                return Err(self.exit_text());
            }
            waiting.next += 1;
            let id = waiting.next;
            waiting.calls.insert(id, sender);
            id
        };
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let answered = match timeout {
            Some(timeout) => answer.recv_timeout(timeout),
            None => answer.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match answered {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Disconnected) => Err(self.exit_text()),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.waiting).calls.remove(&id);
                Err(format!("{} did not answer in time ({method})", self.name))
            }
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.write(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn answer(&self, id: &Value, result: Value) {
        self.write(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn refuse(&self, id: &Value) {
        self.write(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": UNKNOWN_METHOD, "message": "Method not found" } }));
    }

    fn exit_text(&self) -> String {
        let said = String::from_utf8_lossy(&lock(&self.stderr)).trim().to_string();
        if said.is_empty() { format!("{} exited unexpectedly", self.name) } else { format!("{} exited: {said}", self.name) }
    }

    fn is_open(&self) -> bool {
        !lock(&self.waiting).closed
    }

    /// Whether the agent names this capability, e.g. `/sessionCapabilities/resume`.
    fn can(&self, pointer: &str) -> bool {
        self.capabilities.get().and_then(|all| all.pointer(pointer)).is_some_and(|value| !matches!(value, Value::Null | Value::Bool(false)))
    }

    /// *blocking* for at most [`TERM_GRACE`]. Ends the process and what it started.
    fn close(&self) {
        lock(&self.lines).take();
        terminate(&self.child, TERM_GRACE, true);
    }
}

/// Closes a connection that was opened to look something up, whichever way that ends.
struct Closing(Arc<Connection>);

impl Drop for Closing {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Answers a permission request with one of its options, or as cancelled.
fn outcome(option: Option<&str>) -> Value {
    match option {
        Some(option) => json!({ "outcome": { "outcome": "selected", "optionId": option } }),
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    }
}

/// The parameters of `session/new`, and with an id those of `session/resume` and `session/load`.
fn session_params(connection: &Connection, cwd: &Path, add_dirs: &[PathBuf], servers: &[McpServerConfig], id: Option<&str>) -> Value {
    let servers: Vec<Value> = servers
        .iter()
        .filter(|server| server.enabled && !server.name.trim().is_empty())
        .map(|server| {
            let env: Vec<Value> = server.env.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect();
            // the protocol wants a full path
            let command = crate::env::find(&server.command).unwrap_or_else(|| PathBuf::from(&server.command));
            json!({ "name": server.name, "command": command, "args": server.args, "env": env })
        })
        .collect();
    let mut params = json!({ "cwd": cwd, "mcpServers": servers });
    if connection.can("/sessionCapabilities/additionalDirectories") && !add_dirs.is_empty() {
        params["additionalDirectories"] = json!(add_dirs);
    }
    if let Some(id) = id {
        params["sessionId"] = json!(id);
    }
    params
}

// ---------------------------------------------------------------------------------------------
// Options of a conversation: model, effort, mode
// ---------------------------------------------------------------------------------------------

/// The `configOptions` of a conversation.
#[derive(Debug, Clone, Default, PartialEq)]
struct Config(Vec<Value>);

impl Config {
    /// Takes over the options in an answer or update, when it has them.
    fn read(&mut self, from: &Value) {
        if let Some(options) = from.get("configOptions").and_then(Value::as_array) {
            self.0 = options.clone();
        }
    }

    fn by(&self, key: &str, value: &str) -> Option<&Value> {
        self.0.iter().find(|option| str_field(option, key) == Some(value))
    }

    fn current(&self, category: &str) -> Option<&str> {
        str_field(self.by("category", category)?, "currentValue")
    }

    /// The (value, name) pairs of an option; they may come in groups.
    fn choices(option: &Value) -> Vec<(&str, &str)> {
        let list = option.get("options").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        list.iter()
            .flat_map(|entry| match entry.get("options").and_then(Value::as_array) {
                Some(group) => group.iter().collect(),
                None => vec![entry],
            })
            .filter_map(|entry| str_field(entry, "value").map(|value| (value, str_field(entry, "name").unwrap_or(value))))
            .collect()
    }

    fn models(&self) -> Vec<ModelChoice> {
        let option = self.by("category", "model");
        option.map(Config::choices).unwrap_or_default().into_iter().map(|(id, label)| ModelChoice { id: Some(id.to_string()), label: label.to_string() }).collect()
    }

    fn efforts(&self) -> Vec<String> {
        self.by("category", "thought_level").map(Config::choices).unwrap_or_default().into_iter().map(|(id, _)| id.to_string()).collect()
    }
}

/// What the turns run with.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Launch {
    model: Option<String>,
    effort: Option<String>,
    mode: &'static str,
}

/// *blocking*. Brings the conversation's options in line with `launch`. `initial` is what they
/// were when it was opened: "Default" goes back to that.
fn apply(connection: &Connection, agent: &Agent, session: &str, config: &mut Config, initial: &Config, launch: &Launch) -> Result<(), String> {
    let set = |config: &mut Config, id: &str, value: &str| -> Result<(), String> {
        let answer = connection.request("session/set_config_option", json!({ "sessionId": session, "configId": id, "value": value }), Some(LOOKUP_TIMEOUT))?;
        config.read(&answer);
        Ok(())
    };
    // the model first: which efforts there are depends on it
    for (category, chosen) in [("model", &launch.model), ("thought_level", &launch.effort)] {
        let Some(option) = config.by("category", category).cloned() else {
            continue;
        };
        let wanted = chosen.as_deref().or_else(|| initial.current(category)).unwrap_or_default();
        let offered = Config::choices(&option).iter().any(|(value, _)| *value == wanted);
        if category == "model" && chosen.is_some() && !offered {
            return Err(format!("{} does not offer the model {wanted}; choose another one", connection.name));
        }
        if offered && str_field(&option, "currentValue") != Some(wanted) {
            set(config, str_field(&option, "id").unwrap_or(category), wanted)?;
        }
    }
    // The mode decides whether it asks at all: never run in one that was not asked for
    let wanted = if launch.mode == PLAN_MODE { agent.plan_mode } else { agent.ask_mode };
    let is_wanted = |value: &str| value.rsplit('#').next() == Some(wanted);
    let option = config.by("category", "mode").cloned().unwrap_or_default();
    if !str_field(&option, "currentValue").is_some_and(is_wanted) {
        let choices = Config::choices(&option);
        let Some((value, _)) = choices.iter().find(|(value, _)| is_wanted(value)) else {
            return Err(format!("{} has no \"{wanted}\" mode, so Tandom can not keep to the chosen permissions. Update it, or Tandom.", connection.name));
        };
        set(config, str_field(&option, "id").unwrap_or("mode"), value)?;
    }
    if let Some((id, value)) = agent.ask_option {
        if config.by("id", id).is_some_and(|option| str_field(option, "currentValue") != Some(value)) {
            set(config, id, value)?;
        }
    }
    Ok(())
}

/// What each agent last offered, and when it was asked.
static OFFERED: Mutex<Vec<(Provider, Config)>> = Mutex::new(Vec::new());
static ASKED: Mutex<Vec<(Provider, Instant)>> = Mutex::new(Vec::new());
/// Why an agent did not list its models the last time. Not in here: it did, or was not asked yet.
static FAILED: Mutex<Vec<(Provider, String)>> = Mutex::new(Vec::new());

/// Keeps how asking `provider` went; true for a failure that was not the last one too. An agent
/// that is not signed in is asked again and again, and the log needs to say that only once.
fn is_new_failure(failed: &mut Vec<(Provider, String)>, provider: Provider, error: Option<&str>) -> bool {
    let known = failed.iter().any(|(of, why)| *of == provider && Some(why.as_str()) == error);
    if !known {
        failed.retain(|(of, _)| *of != provider);
        failed.extend(error.map(|why| (provider, why.to_string())));
    }
    error.is_some() && !known
}

fn remember(provider: Provider, config: &Config) {
    let mut offered = lock(&OFFERED);
    offered.retain(|(known, _)| *known != provider);
    offered.push((provider, config.clone()));
}

fn offered(provider: Provider) -> Config {
    lock(&OFFERED).iter().find(|(known, _)| *known == provider).map(|(_, config)| config.clone()).unwrap_or_default()
}

/// *instant*. The models `provider` last listed, without a "Default"; none until it was asked.
pub fn listed_models(provider: Provider) -> Vec<ModelChoice> {
    offered(provider).models()
}

/// *instant*. The efforts `provider` last listed.
pub fn listed_efforts(provider: Provider) -> Vec<String> {
    offered(provider).efforts()
}

/// *blocking*. Asks every installed agent which models it has, unless it was asked just now.
/// Runs no model. `again`: ask in any case.
pub fn refresh_models(again: bool) {
    std::thread::scope(|scope| {
        for agent in &AGENTS {
            let provider = agent.provider;
            {
                let mut asked = lock(&ASKED);
                let fresh = asked.iter().any(|(known, at)| *known == provider && at.elapsed() < FRESH);
                if (fresh && !again) || provider.find_program().is_none() {
                    continue;
                }
                asked.retain(|(known, _)| *known != provider);
                asked.push((provider, Instant::now()));
            }
            scope.spawn(move || {
                let error = ask_models(agent, None).err();
                let is_new = is_new_failure(&mut lock(&FAILED), provider, error.as_deref());
                if let Some(e) = error {
                    if is_new {
                        crate::log::info(&format!("{} did not list its models: {e}", provider.cli_name()));
                    }
                    // it may be signed in by the next time
                    lock(&ASKED).retain(|(known, _)| *known != provider);
                }
            });
        }
    });
}

fn ask_models(agent: &Agent, program: Option<&Path>) -> Result<(), String> {
    // a folder of its own, so that the empty conversation is in no project's history
    let cwd = scratch_dir()?;
    let connection = Closing(Connection::open(agent, program, &cwd, &[], refuse_all())?);
    let answer = connection.0.request("session/new", session_params(&connection.0, &cwd, &[], &[], None), Some(LOOKUP_TIMEOUT))?;
    let mut config = Config::default();
    config.read(&answer);
    remember(agent.provider, &config);
    forget(&connection.0, &answer);
    Ok(())
}

/// Takes a conversation that was only opened to look something up out of the agent's history.
fn forget(connection: &Connection, opened: &Value) {
    if let Some(id) = str_field(opened, "sessionId").filter(|_| connection.can("/sessionCapabilities/delete")) {
        let _ = connection.request("session/delete", json!({ "sessionId": id }), Some(LOOKUP_TIMEOUT));
    }
}

fn scratch_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("tandom-agents");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    Ok(std::fs::canonicalize(&dir).unwrap_or(dir))
}

/// For a connection that is only asked things: nothing it wants is allowed.
fn refuse_all() -> OnMessage {
    Box::new(|connection, method, id, params| {
        if let Some(id) = id {
            refuse_request(connection, method, id, params);
        }
    })
}

fn refuse_request(connection: &Connection, method: &str, id: &Value, params: &Value) {
    if method == "session/request_permission" {
        connection.answer(id, outcome(option_of(params, "reject").as_deref()));
    } else {
        connection.refuse(id);
    }
}

/// The option of a permission request that allows or rejects, this once when there is one.
fn option_of(params: &Value, what: &str) -> Option<String> {
    let options = params.get("options").and_then(Value::as_array)?;
    let of = |kind: String| options.iter().find(|option| str_field(option, "kind") == Some(&kind)).and_then(|option| str_field(option, "optionId"));
    of(format!("{what}_once")).or_else(|| of(format!("{what}_always"))).map(String::from)
}

// ---------------------------------------------------------------------------------------------
// Updates to events
// ---------------------------------------------------------------------------------------------

/// Turns the `session/update`s of a conversation into events.
#[derive(Default)]
struct Parser {
    cwd: PathBuf,
    /// The names of the MCP servers of the conversation, to tell their tools by.
    servers: Vec<String>,
    /// The text block that is streaming, and the message it is of.
    text: String,
    message: Option<String>,
    calls: HashMap<String, Call>,
    /// Why the turn failed, when the agent said so in a message.
    failure: Option<String>,
}

/// A tool call, put together from what its updates said so far.
#[derive(Default, Clone)]
struct Call {
    /// The first title: the tool's own name with most agents. Later ones describe the call.
    title: String,
    latest_title: String,
    kind: String,
    input: Value,
    paths: Vec<String>,
    /// (path, old text, new text) of its `diff` contents.
    diffs: Vec<(String, String, String)>,
    /// How many rows it was shown as; 0: not shown yet.
    rows: usize,
}

/// A tool call the way the panel knows them: Claude's tool names and inputs.
#[derive(Debug, Clone, PartialEq)]
struct Known {
    name: String,
    input: Value,
    summary: String,
}

/// The tool calls whose news comes as an update of its own.
fn is_task_list(title: &str) -> bool {
    matches!(title.to_ascii_lowercase().replace('_', "").as_str(), "todolist" | "todowrite" | "updatetodo")
}

impl Call {
    fn read(&mut self, update: &Value, cwd: &Path) {
        if let Some(title) = str_field(update, "title").filter(|title| !title.is_empty()) {
            if self.title.is_empty() {
                self.title = title.to_string();
            }
            self.latest_title = title.to_string();
        }
        if let Some(kind) = str_field(update, "kind") {
            self.kind = kind.to_string();
        }
        let contents = update.get("content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let given = update.get("rawInput").filter(|input| input.as_object().is_some_and(|input| !input.is_empty())).cloned();
        // or as JSON text, before the call runs
        let told = || contents.first().and_then(|c| str_field(c.get("content")?, "text")).and_then(|text| serde_json::from_str::<Value>(text).ok()).filter(Value::is_object);
        if let Some(Value::Object(input)) = given.or_else(|| self.input.is_null().then(told).flatten()) {
            // added to what is known: a permission request may name other fields
            match &mut self.input {
                Value::Object(known) => known.extend(input),
                known => *known = Value::Object(input),
            }
        }
        let absolute = |path: &str| cwd.join(path).to_string_lossy().into_owned();
        if let Some(locations) = update.get("locations").and_then(Value::as_array).filter(|list| !list.is_empty()) {
            self.paths = locations.iter().filter_map(|location| str_field(location, "path")).map(absolute).collect();
        }
        let diffs: Vec<_> = contents
            .iter()
            .filter(|content| str_field(content, "type") == Some("diff"))
            .filter_map(|diff| {
                let text = |key| str_field(diff, key).unwrap_or_default().to_string();
                Some((absolute(str_field(diff, "path")?), text("oldText"), text("newText")))
            })
            .collect();
        if !diffs.is_empty() {
            self.diffs = diffs;
        }
    }

    fn field(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|name| str_field(&self.input, name)).filter(|text| !text.is_empty())
    }

    fn command(&self) -> Option<&str> {
        self.field(&["command", "cmd", "CommandLine"])
    }

    /// Every file the call is about, as full paths.
    fn files(&self, cwd: &Path) -> Vec<String> {
        let named = self.field(&["file_path", "path", "filePath", "fileName", "filename", "TargetFile", "AbsolutePath"]);
        let mut files: Vec<String> = Vec::new();
        for path in self.diffs.iter().map(|diff| diff.0.clone()).chain(named.map(|path| cwd.join(path).to_string_lossy().into_owned())).chain(self.paths.iter().cloned()) {
            if !files.contains(&path) {
                files.push(path);
            }
        }
        files
    }

    /// Whether it says enough to be shown: a call may start without its input.
    fn told(&self, cwd: &Path) -> bool {
        match self.kind.as_str() {
            "execute" => self.command().is_some(),
            "edit" | "delete" | "read" => !self.files(cwd).is_empty(),
            _ => !self.input.is_null(),
        }
    }

    /// The MCP tool it calls, named as Claude names them (`mcp__server__tool`).
    fn mcp_name(&self, servers: &[String]) -> Option<String> {
        if self.title.starts_with("mcp__") {
            return Some(self.title.clone());
        }
        servers.iter().find_map(|server| {
            let tool = self.title.strip_prefix(server.as_str())?.strip_prefix(['-', '/', '.', ':', '_'])?.trim_start_matches(['_', ' ']);
            (!tool.is_empty() && !tool.contains(char::is_whitespace)).then(|| format!("mcp__{server}__{tool}"))
        })
    }

    /// The rows it is shown as: one, or one per file it edits.
    fn known(&self, cwd: &Path, servers: &[String]) -> Vec<Known> {
        let known = |name: &str, input: Value| Known { name: name.to_string(), summary: tool_summary(name, &input), input };
        if let Some(name) = self.mcp_name(servers) {
            return vec![known(&name, self.input.clone())];
        }
        let files = self.files(cwd);
        let file = files.first().cloned().unwrap_or_default();
        match self.kind.as_str() {
            "execute" => vec![known("Bash", json!({ "command": self.command().unwrap_or(&self.latest_title) }))],
            "read" => vec![known("Read", json!({ "file_path": file }))],
            "edit" if !self.diffs.is_empty() => self
                .diffs
                .iter()
                .map(|(path, old, new)| match old.is_empty() {
                    true => known("Write", json!({ "file_path": path, "content": new })),
                    false => known("Edit", json!({ "file_path": path, "old_string": old, "new_string": new })),
                })
                .collect(),
            "edit" => {
                let old = self.field(&["old_string", "oldString", "old_str"]);
                let new = self.field(&["new_string", "newString", "new_str"]);
                vec![match (old, new, self.field(&["content", "file_text", "contents"])) {
                    (Some(old), new, _) => known("Edit", json!({ "file_path": file, "old_string": old, "new_string": new.unwrap_or_default() })),
                    (None, _, Some(content)) => known("Write", json!({ "file_path": file, "content": content })),
                    _ => known("Edit", json!({ "file_path": file })),
                }]
            }
            "delete" => files.iter().map(|path| Known { name: "Delete".into(), input: json!({}), summary: path.clone() }).collect(),
            "search" => vec![known("Grep", json!({ "pattern": self.field(&["pattern", "query", "Query"]).unwrap_or(&self.latest_title) }))],
            "fetch" => vec![Known {
                name: "WebFetch".into(),
                input: self.input.clone(),
                summary: one_line(self.field(&["url", "query"]).unwrap_or(&self.latest_title), 80),
            }],
            _ => {
                let name = one_line(&self.title, 40);
                let mut shown = known(&name, self.input.clone());
                if shown.summary.is_empty() && self.latest_title != self.title {
                    shown.summary = one_line(&self.latest_title, 80);
                }
                vec![shown]
            }
        }
    }
}

/// The text of a call's `content` blocks.
fn content_text(update: &Value) -> Option<String> {
    let contents = update.get("content")?.as_array()?;
    let texts: Vec<&str> = contents.iter().filter_map(|content| str_field(content.get("content")?, "text")).collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// The id of a call's row: its own, with a number for the files after the first.
fn row_id(call: &str, row: usize) -> String {
    if row == 0 { call.to_string() } else { format!("{call}#{row}") }
}

impl Parser {
    fn new(cwd: &Path, servers: &[McpServerConfig]) -> Parser {
        Parser { cwd: cwd.to_path_buf(), servers: servers.iter().map(|server| server.name.clone()).collect(), ..Parser::default() }
    }

    /// Closes the text block that is streaming.
    fn end_text(&mut self) -> Vec<ClaudeEvent> {
        self.message = None;
        let text = std::mem::take(&mut self.text);
        if text.trim().is_empty() { Vec::new() } else { vec![ClaudeEvent::Text(text)] }
    }

    fn update(&mut self, update: &Value) -> Vec<ClaudeEvent> {
        match str_field(update, "sessionUpdate") {
            Some("agent_message_chunk") => {
                let Some(text) = update.get("content").and_then(|content| str_field(content, "text")).filter(|text| !text.is_empty()) else {
                    return Vec::new();
                };
                if let Some(why) = text.trim_start().strip_prefix(FAILURE) {
                    self.failure = Some(why.split(", Details:").next().unwrap_or(why).trim().to_string());
                    return Vec::new();
                }
                let message = str_field(update, "messageId").map(String::from);
                let mut events = if self.message != message { self.end_text() } else { Vec::new() };
                self.message = message;
                self.text.push_str(text);
                events.push(ClaudeEvent::TextDelta(text.to_string()));
                events
            }
            Some("tool_call" | "tool_call_update") => self.tool(update),
            Some("plan") => {
                let entries = update.get("entries").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                let todos = entries.iter().filter_map(|entry| {
                    let status = match str_field(entry, "status") {
                        Some("completed") => TodoStatus::Completed,
                        Some("in_progress") => TodoStatus::InProgress,
                        _ => TodoStatus::Pending,
                    };
                    Some(Todo { id: None, text: str_field(entry, "content")?.to_string(), active: None, status })
                });
                vec![ClaudeEvent::Todo(TodoStep::Replace(todos.collect()))]
            }
            Some("available_commands_update") => {
                let commands = update.get("availableCommands").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                vec![ClaudeEvent::Commands(commands.iter().filter_map(|command| str_field(command, "name")).map(String::from).collect())]
            }
            _ => Vec::new(),
        }
    }

    fn tool(&mut self, update: &Value) -> Vec<ClaudeEvent> {
        let Some(id) = str_field(update, "toolCallId").map(String::from) else {
            return Vec::new();
        };
        let call = self.calls.entry(id.clone()).or_default();
        call.read(update, &self.cwd);
        if is_task_list(&call.title) {
            return Vec::new();
        }
        let status = str_field(update, "status").unwrap_or_default();
        let ended = matches!(status, "completed" | "failed" | "cancelled");
        let mut events = Vec::new();
        if ended || status == "in_progress" || call.told(&self.cwd) {
            events = self.show(&id);
        }
        if !ended {
            return events;
        }
        let Some(call) = self.calls.remove(&id) else {
            return events;
        };
        let ok = status == "completed";
        let raw = update.get("rawOutput");
        let output = content_text(update)
            .or_else(|| raw?.as_str().map(String::from))
            .or_else(|| str_field(raw?, "content").or_else(|| str_field(raw?, "message")).map(String::from))
            .unwrap_or_default();
        let ran = call.kind == "execute";
        for row in 0..call.rows {
            events.push(ClaudeEvent::ToolResult {
                ok,
                server_url: ran.then(|| crate::dev_server::announced_url(&output)).flatten(),
                reason: (!ok).then(|| one_line(&output, 200)).filter(|reason| !reason.is_empty()),
                output: capped(&output, OUTPUT_CHARS),
                id: Some(row_id(&id, row)),
            });
        }
        if ran {
            // web pages the command opened through Tandom's `open`
            events.extend(crate::browser_shim::opened_urls(&output).into_iter().map(ClaudeEvent::OpenUrl));
        }
        events
    }

    /// Shows call `id` if it was not yet.
    fn show(&mut self, id: &str) -> Vec<ClaudeEvent> {
        let Some(call) = self.calls.get_mut(id).filter(|call| call.rows == 0) else {
            return Vec::new();
        };
        let rows = call.known(&self.cwd, &self.servers);
        call.rows = rows.len();
        let mut events = self.end_text();
        events.extend(rows.into_iter().enumerate().map(|(row, known)| ClaudeEvent::ToolUse {
            lines: tool_line_counts(&known.name, &known.input),
            detail: tool_detail(&known.name, &known.input),
            name: known.name,
            summary: known.summary,
            id: Some(row_id(id, row)),
            parent: None,
        }));
        events
    }
}

// ---------------------------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allow,
    Reject,
    Ask,
}

/// What `mode` says about a call: the one place where that is decided, for every agent.
fn decide(mode: &str, call: &Call, name: &str, cwd: &Path, roots: &[PathBuf]) -> Decision {
    // Tandom's own tools, as for Claude (see `app_tools.rs`)
    let own = |tools: &[&str]| name.strip_prefix("mcp__tandom__").is_some_and(|tool| tools.contains(&tool));
    let reads = matches!(call.kind.as_str(), "read" | "search" | "fetch" | "think");
    match mode {
        FULL_ACCESS_MODE => Decision::Allow,
        _ if own(crate::app_tools::READ_ONLY) => Decision::Allow,
        EDITS_MODE if own(crate::app_tools::AUTO_ALLOWED) => Decision::Allow,
        // whatever kind of call the agent says it is
        PLAN_MODE if name.starts_with("mcp__tandom__") => Decision::Reject,
        PLAN_MODE if reads => Decision::Ask,
        PLAN_MODE => Decision::Reject,
        EDITS_MODE if call.kind == "edit" => {
            let files = call.files(cwd);
            let inside = |file: &String| roots.iter().any(|root| is_inside(Path::new(file), root));
            if !files.is_empty() && files.iter().all(inside) { Decision::Allow } else { Decision::Ask }
        }
        _ => Decision::Ask,
    }
}

/// Whether `file`, which may not exist yet, is really in `root`: links are followed.
fn is_inside(file: &Path, root: &Path) -> bool {
    if file.components().any(|part| part == Component::ParentDir) {
        return false;
    }
    let Ok(root) = std::fs::canonicalize(root) else {
        return false;
    };
    // the nearest part that exists; a link that leads nowhere counts as existing and is refused
    let nearest = file.ancestors().find(|part| part.symlink_metadata().is_ok());
    nearest.and_then(|part| std::fs::canonicalize(part).ok()).is_some_and(|real| real.starts_with(root))
}

/// A request that waits for the user.
struct Pending {
    rpc: Value,
    allow: Option<String>,
    reject: Option<String>,
    /// For a question: the options by their label.
    answers: Vec<(String, String)>,
}

/// The question in a permission request that offers several ways to say yes.
fn question_of(params: &Value, title: &str) -> Option<(Question, Vec<(String, String)>)> {
    let options = params.get("options").and_then(Value::as_array)?;
    let answers: Vec<(String, String)> = options
        .iter()
        .filter(|option| str_field(option, "kind") == Some("allow_once"))
        .filter_map(|option| Some((str_field(option, "name")?.to_string(), str_field(option, "optionId")?.to_string())))
        .collect();
    if answers.len() < 2 {
        return None;
    }
    let question = params.get("toolCall").and_then(content_text).unwrap_or_else(|| title.to_string());
    let options = answers.iter().map(|(label, _)| QuestionOption { label: label.clone(), description: String::new() }).collect();
    Some((Question { question, header: String::new(), options, multi_select: false }, answers))
}

// ---------------------------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------------------------

type Callback = Arc<dyn Fn(ClaudeEvent) + Send + Sync>;

/// A conversation with one of [`AGENTS`]; [`crate::api::ClaudeSession`] wraps it. Every turn ends
/// with `Done`, also when the process died: the next one starts it again and resumes.
pub struct Session {
    shared: Arc<Shared>,
}

struct Shared {
    agent: &'static Agent,
    program: Option<PathBuf>,
    cwd: PathBuf,
    add_dirs: Vec<PathBuf>,
    instructions: Option<String>,
    mcp_servers: Vec<McpServerConfig>,
    /// The session plans: Tandom's own tools only look then, also when the agent does not ask.
    look_only: Arc<AtomicBool>,
    on_event: Callback,
    state: Mutex<State>,
    /// Held while events go out, so calls never overlap. Lock order: `emit` before `state`.
    emit: Mutex<()>,
    first_id: OnceLock<String>,
}

struct State {
    launch: Launch,
    connection: Option<Arc<Connection>>,
    /// The conversation to resume; `None` until it was opened.
    session: Option<String>,
    config: Config,
    initial: Config,
    parser: Parser,
    pending: HashMap<String, Pending>,
    denied: Vec<String>,
    /// Answers in the user's own words, which no option stands for: sent after the turn.
    own_words: Vec<String>,
    /// The number of the running turn.
    turn: Option<u64>,
    turns: u64,
    stopping: bool,
    /// `session/load` repeats the conversation: that is not news.
    replaying: bool,
    closed: bool,
}

impl Session {
    /// Prepares a conversation in `cwd`. The agent starts with the first prompt. With
    /// `options.resume`, `SessionStarted` is emitted at once.
    pub fn start(cwd: &Path, options: &ClaudeOptions, on_event: impl Fn(ClaudeEvent) + Send + Sync + 'static) -> Result<Session, String> {
        let agent = agent(options.provider).ok_or("This agent does not speak the Agent Client Protocol")?;
        if !cwd.is_dir() {
            return Err(format!("Folder not found: {}", cwd.display()));
        }
        if options.program.is_none() && options.provider.find_program().is_none() {
            return Err(options.provider.not_found());
        }
        let resume = options.resume.clone().filter(|id| !id.trim().is_empty());
        let mode = mode_arg(options.permission_mode.as_deref());
        let look_only = Arc::new(AtomicBool::new(mode == PLAN_MODE));
        let shared = Arc::new(Shared {
            agent,
            program: options.program.clone(),
            // agents compare it with the real path of the files they touch
            cwd: std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf()),
            add_dirs: options.add_dirs.clone(),
            instructions: options.system_prompt_addition.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(String::from),
            // the process stays when another mode is chosen
            mcp_servers: crate::app_tools::switched(&options.mcp_servers, &look_only),
            look_only,
            on_event: Arc::new(on_event),
            state: Mutex::new(State {
                launch: Launch {
                    model: clean_model(options.model.as_deref()),
                    effort: clean_model(options.effort.as_deref()),
                    mode,
                },
                connection: None,
                session: resume.clone(),
                config: Config::default(),
                initial: Config::default(),
                parser: Parser::default(),
                pending: HashMap::new(),
                denied: Vec::new(),
                own_words: Vec::new(),
                turn: None,
                turns: 0,
                stopping: false,
                replaying: false,
                closed: false,
            }),
            emit: Mutex::new(()),
            first_id: OnceLock::new(),
        });
        if let Some(id) = resume {
            let _ = shared.first_id.set(id.clone());
            shared.emit(vec![ClaudeEvent::SessionStarted { session_id: id, model: None }]);
        }
        Ok(Session { shared })
    }

    /// Starts a turn with this prompt and returns at once. Fails, sending nothing, when an
    /// attachment is refused or a turn is still running.
    pub fn send(&self, prompt: &str, attachments: &[Attachment]) -> Result<(), String> {
        let (text, images) = crate::codex::prompt_parts(prompt, attachments, &self.shared.cwd)?;
        let mut blocks = vec![json!({ "type": "text", "text": text })];
        blocks.extend(images.iter().map(|(kind, data)| {
            use base64::Engine;
            json!({ "type": "image", "mimeType": format!("image/{kind}"), "data": base64::engine::general_purpose::STANDARD.encode(data) })
        }));
        let mut state = lock(&self.shared.state);
        let name = self.shared.agent.provider.name();
        if state.closed {
            return Err(format!("This {name} session was closed"));
        }
        if state.turn.is_some() {
            return Err(format!("{name} is still working on the previous prompt"));
        }
        let turn = state.turns + 1;
        let shared = self.shared.clone();
        std::thread::Builder::new().name("acp-turn".into()).spawn(move || shared.run_turn(turn, blocks)).map_err(|e| format!("Could not start {name}: {e}"))?;
        // the thread waits for the lock we hold, so it sees this turn
        state.turns = turn;
        state.turn = Some(turn);
        state.stopping = false;
        state.denied.clear();
        state.own_words.clear();
        Ok(())
    }

    /// Asks the agent to end the turn, and kills it when it does not. Returns at once.
    pub fn stop(&self) {
        let (connection, session, turn) = {
            let mut state = lock(&self.shared.state);
            let Some(turn) = state.turn.filter(|_| !state.stopping) else {
                return;
            };
            state.stopping = true;
            let pending: Vec<Pending> = state.pending.drain().map(|(_, pending)| pending).collect();
            if let Some(connection) = &state.connection {
                pending.iter().for_each(|pending| connection.answer(&pending.rpc, outcome(None)));
            }
            (state.connection.clone(), state.session.clone(), turn)
        };
        if let (Some(connection), Some(session)) = (&connection, session) {
            connection.notify("session/cancel", json!({ "sessionId": session }));
        }
        let shared = self.shared.clone();
        let _ = std::thread::Builder::new().name("acp-stop".into()).spawn(move || {
            let deadline = Instant::now() + STOP_GRACE;
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
                if lock(&shared.state).turn != Some(turn) {
                    return;
                }
            }
            // the turn's thread then finds it gone and ends the turn
            let connection = lock(&shared.state).connection.clone();
            if let Some(connection) = connection {
                connection.close();
            }
        });
    }

    /// The model, effort and permission mode of the following turns; a new mode also counts for
    /// what the running turn asks from now on.
    pub fn set_model(&self, model: Option<String>) {
        lock(&self.shared.state).launch.model = clean_model(model.as_deref());
    }

    pub fn model(&self) -> Option<String> {
        lock(&self.shared.state).launch.model.clone()
    }

    pub fn set_effort(&self, effort: Option<String>) {
        lock(&self.shared.state).launch.effort = clean_model(effort.as_deref());
    }

    pub fn effort(&self) -> Option<String> {
        lock(&self.shared.state).launch.effort.clone()
    }

    pub fn set_permission_mode(&self, mode: Option<String>) {
        let mode = mode_arg(mode.as_deref());
        lock(&self.shared.state).launch.mode = mode;
        self.shared.look_only.store(mode == PLAN_MODE, Ordering::SeqCst);
    }

    pub fn permission_mode(&self) -> String {
        lock(&self.shared.state).launch.mode.to_string()
    }

    pub fn respond_permission(&self, request_id: &str, allow: bool, _input: &Value) {
        let mut state = lock(&self.shared.state);
        if let Some(pending) = state.pending.remove(request_id) {
            let option = if allow { pending.allow } else { pending.reject };
            if let Some(connection) = &state.connection {
                connection.answer(&pending.rpc, outcome(option.as_deref()));
            }
        }
    }

    pub fn answer_questions(&self, request_id: &str, _input: &Value, answers: Option<&[(String, String)]>) {
        let mut state = lock(&self.shared.state);
        let Some(pending) = state.pending.remove(request_id) else {
            return;
        };
        let answer = answers.and_then(|answers| answers.first());
        let option = answer.and_then(|(_, said)| pending.answers.iter().find(|(label, _)| label == said)).map(|(_, option)| option.clone());
        if let (None, Some((question, said))) = (&option, answer) {
            state.own_words.push(format!("My answer to \"{question}\": {said}"));
        }
        if let Some(connection) = &state.connection {
            connection.answer(&pending.rpc, outcome(option.or(pending.reject).as_deref()));
        }
    }

    /// Always false: when the process is gone the next `send` starts a new one.
    pub fn has_exited(&self) -> bool {
        false
    }

    pub fn provider(&self) -> Provider {
        self.shared.agent.provider
    }

    pub fn session_id(&self) -> Option<String> {
        self.shared.first_id.get().cloned()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let connection = {
            let mut state = lock(&self.shared.state);
            state.closed = true;
            state.connection.take()
        };
        if let Some(connection) = connection {
            connection.close();
        }
    }
}

impl Shared {
    fn emit(&self, events: Vec<ClaudeEvent>) {
        let _emit = lock(&self.emit);
        events.into_iter().for_each(|event| (self.on_event)(event));
    }

    /// The turn's own thread: from the prompt to `Done`.
    fn run_turn(self: Arc<Shared>, turn: u64, blocks: Vec<Value>) {
        let result = self.prompt(blocks);
        let _emit = lock(&self.emit);
        let mut events;
        {
            let mut state = lock(&self.state);
            if state.closed || state.turn != Some(turn) {
                return;
            }
            events = state.parser.end_text();
            state.turn = None;
            // what never got an answer (its request died with the turn)
            state.pending.clear();
            state.parser.calls.clear();
            let stopped = std::mem::take(&mut state.stopping);
            let mut ok = false;
            let failure = state.parser.failure.take();
            match failure.map_or(result, Err) {
                Ok(answer) => {
                    events.extend(usage_event(&answer));
                    match str_field(&answer, "stopReason") {
                        Some("cancelled") => {}
                        Some("refusal") => events.push(ClaudeEvent::Error(format!("{} refused to go on", self.agent.provider.name()))),
                        Some("max_tokens") => events.push(ClaudeEvent::Error("The answer was cut off: it reached the model's limit".into())),
                        _ => ok = !stopped,
                    }
                }
                Err(_) if stopped => {}
                Err(e) => events.push(ClaudeEvent::Error(e)),
            }
            events.push(ClaudeEvent::Done { ok, cost_usd: None, denied_tools: std::mem::take(&mut state.denied) });
        }
        events.into_iter().for_each(|event| (self.on_event)(event));
    }

    fn prompt(self: &Arc<Shared>, mut blocks: Vec<Value>) -> Result<Value, String> {
        let (connection, opened) = self.connect()?;
        let (session, launch, mut config, initial) = {
            let state = lock(&self.state);
            (state.session.clone().unwrap_or_default(), state.launch.clone(), state.config.clone(), state.initial.clone())
        };
        let applied = apply(&connection, self.agent, &session, &mut config, &initial, &launch);
        let model = config.current("model").map(String::from);
        remember(self.agent.provider, &config);
        lock(&self.state).config = config;
        applied?;
        self.emit(vec![ClaudeEvent::SessionStarted { session_id: session.clone(), model }]);
        if blocks.iter().any(|block| str_field(block, "type") == Some("image")) && !connection.can("/promptCapabilities/image") {
            return Err(format!("{} does not take images", connection.name));
        }
        // once per process: the conversation keeps them. After the prompt, as its title is made of the start
        if let Some(text) = self.instructions.as_ref().filter(|_| opened) {
            blocks.push(json!({ "type": "text", "text": format!("\n\n{}\n{text}\n{}", INSTRUCTIONS.0, INSTRUCTIONS.1) }));
        }
        loop {
            if lock(&self.state).stopping {
                return Ok(json!({ "stopReason": "cancelled" }));
            }
            let answer = connection.request("session/prompt", json!({ "sessionId": session, "prompt": blocks }), None)?;
            let words = std::mem::take(&mut lock(&self.state).own_words);
            if words.is_empty() || str_field(&answer, "stopReason") != Some("end_turn") {
                return Ok(answer);
            }
            blocks = vec![json!({ "type": "text", "text": words.join("\n") })];
        }
    }

    /// The running agent with the conversation open, started when it is not (then `true`).
    fn connect(self: &Arc<Shared>) -> Result<(Arc<Connection>, bool), String> {
        let (known, resume) = {
            let state = lock(&self.state);
            (state.connection.clone(), state.session.clone())
        };
        if let Some(connection) = &known {
            if connection.is_open() {
                return Ok((connection.clone(), false));
            }
            connection.close();
        }
        let shared = Arc::downgrade(self);
        let on_message: OnMessage = Box::new(move |connection, method, id, params| match (shared.upgrade(), id) {
            (Some(shared), Some(id)) if method == "session/request_permission" => shared.asked(connection, id, params),
            (Some(shared), None) if method == "session/update" => shared.updated(params),
            (_, Some(id)) => refuse_request(connection, method, id, params),
            _ => {}
        });
        let connection = Connection::open(self.agent, self.program.as_deref(), &self.cwd, &self.add_dirs, on_message)?;
        {
            let mut state = lock(&self.state);
            if state.closed || state.stopping {
                drop(state);
                connection.close();
                return Err("Stopped".into());
            }
            state.connection = Some(connection.clone());
            state.parser = Parser::new(&self.cwd, &self.mcp_servers);
            state.replaying = resume.is_some();
        }
        if known.is_some() {
            self.emit(vec![ClaudeEvent::ProcessReplaced]);
        }
        let method = match &resume {
            None => "session/new",
            Some(_) if connection.can("/sessionCapabilities/resume") => "session/resume",
            Some(_) => "session/load",
        };
        let params = session_params(&connection, &self.cwd, &self.add_dirs, &self.mcp_servers, resume.as_deref());
        let answer = connection.request(method, params, Some(START_TIMEOUT));
        let mut state = lock(&self.state);
        state.replaying = false;
        let opened = answer.and_then(|answer| {
            let id = resume.or_else(|| str_field(&answer, "sessionId").map(String::from));
            Ok((id.ok_or_else(|| format!("{} opened no conversation", connection.name))?, answer))
        });
        match opened {
            Ok((id, answer)) => {
                state.config.read(&answer);
                state.initial = state.config.clone();
                let _ = self.first_id.set(id.clone());
                state.session = Some(id);
                Ok((connection, true))
            }
            Err(e) => {
                // so that the next prompt tries again, by then perhaps signed in
                state.connection = None;
                drop(state);
                connection.close();
                Err(e)
            }
        }
    }

    /// A `session/update`; on the connection's reader thread.
    fn updated(&self, params: &Value) {
        let update = params.get("update").unwrap_or(&Value::Null);
        let _emit = lock(&self.emit);
        let events = {
            let mut state = lock(&self.state);
            // of another conversation: a subagent's
            let ours = match (&state.session, str_field(params, "sessionId")) {
                (Some(ours), Some(theirs)) => ours == theirs,
                _ => true,
            };
            if state.closed || !ours {
                return;
            }
            match str_field(update, "sessionUpdate") {
                Some("config_option_update") => {
                    state.config.read(update);
                    Vec::new()
                }
                Some("usage_update") => {
                    let model = state.config.current("model").unwrap_or_default().to_string();
                    let number = |key| update.get(key).and_then(Value::as_u64).filter(|n| *n > 0);
                    let window = number("size").map(|tokens| ClaudeEvent::ContextWindow { model: model.clone(), tokens });
                    let used = number("used").map(|tokens| ClaudeEvent::ContextUsed { model: Some(model.clone()), tokens });
                    window.into_iter().chain(used).collect()
                }
                Some("available_commands_update") => state.parser.update(update),
                _ if state.replaying || state.turn.is_none() => Vec::new(),
                _ => state.parser.update(update),
            }
        };
        events.into_iter().for_each(|event| (self.on_event)(event));
    }

    /// The agent wants to do something; on the connection's reader thread.
    fn asked(&self, connection: &Connection, rpc: &Value, params: &Value) {
        let _emit = lock(&self.emit);
        let events = {
            let mut state = lock(&self.state);
            let Some(id) = params.get("toolCall").and_then(|call| str_field(call, "toolCallId")).filter(|_| state.turn.is_some() && !state.stopping && !state.closed) else {
                connection.answer(rpc, outcome(None));
                return;
            };
            let mode = state.launch.mode;
            let parser = &mut state.parser;
            let call = parser.calls.entry(id.to_string()).or_default();
            call.read(&params["toolCall"], &self.cwd);
            let call = call.clone();
            let mut events = parser.show(id);
            let known = call.known(&self.cwd, &parser.servers).into_iter().next().unwrap_or(Known { name: call.title.clone(), input: json!({}), summary: String::new() });
            let asks = call.title.replace('_', "").eq_ignore_ascii_case("AskUserQuestion");
            let question = question_of(params, &call.latest_title).filter(|_| asks || mode != PLAN_MODE);
            let (allow, reject) = (option_of(params, "allow"), option_of(params, "reject"));
            let request_id = rpc.to_string();
            if let Some((question, answers)) = question {
                state.pending.insert(request_id.clone(), Pending { rpc: rpc.clone(), allow, reject, answers });
                events.push(ClaudeEvent::Questions { request_id, tool_use_id: Some(id.to_string()), questions: vec![question], input: known.input });
            } else {
                let roots: Vec<PathBuf> = self.add_dirs.iter().chain([&self.cwd]).cloned().collect();
                match decide(mode, &call, &known.name, &self.cwd, &roots) {
                    // without a way to allow it the user decides nothing either
                    Decision::Allow if allow.is_some() => connection.answer(rpc, outcome(allow.as_deref())),
                    Decision::Reject => {
                        // the plan it wants to carry out is the answer in this mode
                        if call.kind == "switch_mode" || call.title.replace('_', "").eq_ignore_ascii_case("ExitPlanMode") {
                            events.extend(call.field(&["plan", "summary"]).map(String::from).or_else(|| content_text(&params["toolCall"])).map(ClaudeEvent::Text));
                        } else if !state.denied.contains(&known.name) {
                            state.denied.push(known.name);
                        }
                        connection.answer(rpc, outcome(reject.as_deref()));
                    }
                    _ => {
                        state.pending.insert(request_id.clone(), Pending { rpc: rpc.clone(), allow, reject, answers: Vec::new() });
                        events.push(ClaudeEvent::PermissionRequest {
                            request_id,
                            tool_use_id: Some(id.to_string()),
                            tool_name: known.name,
                            summary: known.summary,
                            input: known.input,
                            always: Vec::new(),
                        });
                    }
                }
            }
            events
        };
        events.into_iter().for_each(|event| (self.on_event)(event));
    }
}

/// The tokens a turn took, from the answer to its prompt.
fn usage_event(answer: &Value) -> Option<ClaudeEvent> {
    let usage = answer.get("usage")?;
    let number = |key| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let output = number("outputTokens") + number("thoughtTokens");
    // the total also counts what came from the cache
    let input = number("totalTokens").saturating_sub(output).max(number("inputTokens"));
    (input + output > 0).then_some(ClaudeEvent::Usage { message_id: None, input, output })
}

// ---------------------------------------------------------------------------------------------
// History and one-off questions
// ---------------------------------------------------------------------------------------------

/// A prompt as the user typed it: without the instructions Tandom sent along.
fn without_instructions(text: &str) -> &str {
    text.split(INSTRUCTIONS.0).next().unwrap_or_default().trim()
}

/// Seconds since 1970 of a time as the agents write it (`2026-12-24T20:04:25.276Z`).
pub(crate) fn unix_time(text: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    // days since 1970, with the year starting in March
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    u64::try_from(days * 86_400 + number(11..13)? * 3600 + number(14..16)? * 60 + number(17..19)?).ok()
}

/// *blocking*. What the installed agents have stored for the folder `cwd`. An agent that is not
/// signed in, or does not answer, has nothing to show.
pub fn list_past_sessions(cwd: &Path) -> Vec<PastSession> {
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let list = |agent: &'static Agent| -> Result<Vec<PastSession>, String> {
        let connection = Closing(Connection::open(agent, None, &cwd, &[], refuse_all())?);
        let answer = connection.0.request("session/list", json!({ "cwd": cwd }), Some(LOOKUP_TIMEOUT))?;
        Ok(sessions_in(agent.provider, &cwd, &answer))
    };
    if !cwd.is_dir() {
        return Vec::new();
    }
    std::thread::scope(|scope| {
        let asked: Vec<_> = AGENTS.iter().filter(|agent| agent.provider.find_program().is_some()).map(|agent| scope.spawn(move || list(agent))).collect();
        asked.into_iter().filter_map(|thread| thread.join().ok()?.ok()).flatten().collect()
    })
}

fn sessions_in(provider: Provider, cwd: &Path, answer: &Value) -> Vec<PastSession> {
    let sessions = answer.get("sessions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    sessions
        .iter()
        .filter(|session| str_field(session, "cwd").is_none_or(|dir| Path::new(dir) == cwd))
        .filter_map(|session| {
            let title = without_instructions(str_field(session, "title")?);
            let modified = str_field(session, "updatedAt").and_then(unix_time).unwrap_or(0);
            (!title.is_empty()).then_some(crate::history::past_session(provider, str_field(session, "sessionId")?.to_string(), title, None, modified))
        })
        .collect()
}

/// *blocking*. Has the agent delete the conversations `ids` for good. What went wrong, for the user.
pub(crate) fn delete_sessions(agent: &Agent, program: Option<&Path>, cwd: &Path, ids: &HashSet<String>) -> Vec<String> {
    let name = agent.provider.cli_name();
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let connection = match Connection::open(agent, program, &cwd, &[], refuse_all()) {
        Ok(connection) => Closing(connection),
        Err(error) => return vec![error],
    };
    if !connection.0.can("/sessionCapabilities/delete") {
        return vec![format!("{name} has no way to delete its sessions from another app.")];
    }
    let delete = |id: &String| connection.0.request("session/delete", json!({ "sessionId": id }), Some(LOOKUP_TIMEOUT)).err();
    ids.iter().filter_map(delete).map(|error| format!("{name} did not delete a session: {error}")).collect()
}

/// *blocking*. What was said in the stored conversation `id`: the agent repeats it when it loads.
pub fn load_transcript(provider: Provider, cwd: &Path, id: &str) -> Vec<TranscriptItem> {
    let Some(agent) = agent(provider) else {
        return Vec::new();
    };
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let transcript = Arc::new(Mutex::new(Transcript { parser: Parser::new(&cwd, &[]), ..Transcript::default() }));
    let filling = transcript.clone();
    let on_message: OnMessage = Box::new(move |connection, method, id, params| match id {
        Some(id) => refuse_request(connection, method, id, params),
        None if method == "session/update" => lock(&filling).update(&params["update"]),
        None => {}
    });
    let load = || -> Result<(), String> {
        let connection = Closing(Connection::open(agent, None, &cwd, &[], on_message)?);
        connection.0.request("session/load", session_params(&connection.0, &cwd, &[], &[], Some(id)), Some(START_TIMEOUT))?;
        Ok(())
    };
    if let Err(e) = load() {
        crate::log::info(&format!("{} did not load a conversation: {e}", provider.cli_name()));
    }
    let items = lock(&transcript).finish();
    items
}

/// A conversation put together from the updates that repeat it.
#[derive(Default)]
struct Transcript {
    parser: Parser,
    prompt: String,
    items: Vec<TranscriptItem>,
    /// Where the rows of the calls are, by their id.
    rows: HashMap<String, usize>,
}

impl Transcript {
    fn update(&mut self, update: &Value) {
        if str_field(update, "sessionUpdate") == Some("user_message_chunk") {
            let events = self.parser.end_text();
            self.add(events);
            self.prompt.push_str(update.get("content").and_then(|content| str_field(content, "text")).unwrap_or_default());
            return;
        }
        let events = self.parser.update(update);
        if !events.is_empty() {
            self.end_prompt();
            self.add(events);
        }
    }

    fn end_prompt(&mut self) {
        let prompt = std::mem::take(&mut self.prompt);
        let prompt = without_instructions(&prompt);
        if !prompt.is_empty() {
            self.items.push(TranscriptItem::User(prompt.to_string()));
        }
    }

    fn add(&mut self, events: Vec<ClaudeEvent>) {
        for event in events {
            match event {
                ClaudeEvent::Text(text) => self.items.push(TranscriptItem::Assistant(text)),
                ClaudeEvent::ToolUse { name, summary, id, detail, .. } => {
                    self.rows.insert(id.unwrap_or_default(), self.items.len());
                    self.items.push(TranscriptItem::Tool { name, summary, ok: true, detail, output: None });
                }
                ClaudeEvent::ToolResult { ok: result, output: said, id, .. } => {
                    let row = self.rows.get(&id.unwrap_or_default()).copied();
                    if let Some(TranscriptItem::Tool { ok, output, .. }) = row.and_then(|row| self.items.get_mut(row)) {
                        (*ok, *output) = (result, said);
                    }
                }
                _ => {}
            }
        }
    }

    fn finish(&mut self) -> Vec<TranscriptItem> {
        self.end_prompt();
        let events = self.parser.end_text();
        self.add(events);
        let extra = self.items.len().saturating_sub(crate::history::TRANSCRIPT_ITEMS);
        self.items.split_off(extra)
    }
}

/// *blocking*. One answer to `prompt`, outside any project and without letting the agent do anything.
pub fn ask_once(provider: Provider, program: Option<&Path>, prompt: &str, timeout: Duration) -> Result<String, String> {
    let agent = agent(provider).ok_or("This agent does not speak the Agent Client Protocol")?;
    let cwd = scratch_dir()?;
    let transcript = Arc::new(Mutex::new(Transcript { parser: Parser::new(&cwd, &[]), ..Transcript::default() }));
    let (filling, prompted) = (transcript.clone(), Arc::new(AtomicBool::new(false)));
    let listening = prompted.clone();
    let on_message: OnMessage = Box::new(move |connection, method, id, params| match id {
        Some(id) => refuse_request(connection, method, id, params),
        None if method == "session/update" && listening.load(Ordering::Relaxed) => lock(&filling).update(&params["update"]),
        None => {}
    });
    let connection = Closing(Connection::open(agent, program, &cwd, &[], on_message)?);
    let opened = connection.0.request("session/new", session_params(&connection.0, &cwd, &[], &[], None), Some(START_TIMEOUT))?;
    let mut config = Config::default();
    config.read(&opened);
    let id = str_field(&opened, "sessionId").unwrap_or_default();
    let launch = Launch { model: None, effort: None, mode: ASK_MODE };
    apply(&connection.0, agent, id, &mut config.clone(), &config, &launch)?;
    prompted.store(true, Ordering::Relaxed);
    let answer = connection.0.request("session/prompt", json!({ "sessionId": id, "prompt": [{ "type": "text", "text": prompt }] }), Some(timeout));
    forget(&connection.0, &opened);
    answer?;
    if let Some(why) = lock(&transcript).parser.failure.take() {
        return Err(why);
    }
    let said = lock(&transcript).finish().into_iter().rev().find_map(|item| match item {
        TranscriptItem::Assistant(text) => Some(text),
        _ => None,
    });
    said.ok_or_else(|| format!("{} returned an empty answer", provider.name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser() -> Parser {
        let tandom = McpServerConfig { name: "tandom".into(), enabled: true, ..Default::default() };
        Parser::new(Path::new("/w"), &[tandom])
    }

    /// Name, summary and lines.
    type Row = (String, String, Option<(u32, u32)>);

    /// The rows in `events`.
    fn rows(events: &[ClaudeEvent]) -> Vec<Row> {
        let row = |event: &ClaudeEvent| match event {
            ClaudeEvent::ToolUse { name, summary, lines, .. } => Some((name.clone(), summary.clone(), *lines)),
            _ => None,
        };
        events.iter().filter_map(row).collect()
    }

    fn result(events: &[ClaudeEvent]) -> Option<(bool, Option<String>)> {
        events.iter().find_map(|event| match event {
            ClaudeEvent::ToolResult { ok, output, .. } => Some((*ok, output.clone())),
            _ => None,
        })
    }

    #[test]
    fn the_same_failure_is_logged_once() {
        let mut failed = Vec::new();
        let mut is_new = |provider, error| is_new_failure(&mut failed, provider, error);
        assert!(is_new(Provider::Kimi, Some("not logged in")));
        assert!(!is_new(Provider::Kimi, Some("not logged in")));
        assert!(is_new(Provider::Copilot, Some("not logged in")), "each agent has its own");
        assert!(is_new(Provider::Kimi, Some("no answer")), "another reason is news");
        assert!(!is_new(Provider::Kimi, None));
        assert!(is_new(Provider::Kimi, Some("no answer")), "it worked in between");
    }

    // The updates below are as the CLIs printed them, shortened.

    #[test]
    fn a_copilot_command_and_new_file() {
        let mut parser = parser();
        parser.update(&json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Working. "},"messageId":"1"}));
        let events = parser.update(&json!({"sessionUpdate":"tool_call","toolCallId":"c0","title":"touch made.txt","kind":"execute","status":"pending","rawInput":{"command":"touch made.txt","description":"x"}}));
        assert_eq!(events[0], ClaudeEvent::Text("Working. ".into()));
        assert_eq!(rows(&events), [("Bash".into(), "touch made.txt".into(), None)]);
        // output while it runs is not the end of it
        assert!(parser.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"c0","content":[{"type":"content","content":{"type":"text","text":"a"}}]})).is_empty());
        let events = parser.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"c0","status":"completed","content":[{"type":"content","content":{"type":"text","text":"ab"}}],"rawOutput":{"content":"ab"}}));
        assert_eq!(result(&events), Some((true, Some("ab".into()))));

        let events = parser.update(&json!({"sessionUpdate":"tool_call","toolCallId":"c1","title":"Creating /w/c.txt","kind":"edit","status":"pending","rawInput":{"path":"/w/c.txt","file_text":"hi\nthere\n"},"locations":[{"path":"/w/c.txt"}],"content":[{"type":"diff","path":"/w/c.txt","oldText":"","newText":"hi\nthere\n"}]}));
        assert_eq!(rows(&events), [("Write".into(), "/w/c.txt".into(), Some((2, 0)))]);
    }

    #[test]
    fn a_kimi_call_gives_its_input_as_text() {
        let mut parser = parser();
        let events = parser.update(&json!({"sessionUpdate":"tool_call","toolCallId":"0:c","title":"Bash","kind":"execute","status":"pending","content":[{"type":"content","content":{"type":"text","text":"{\"command\": \"ls -la\"}"}}]}));
        assert_eq!(rows(&events), [("Bash".into(), "ls -la".into(), None)]);
        let events = parser.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"0:c","title":"Running: ls -la","kind":"execute","status":"in_progress","rawInput":{"command":"ls -la"}}));
        assert!(events.is_empty());
        let events = parser.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"0:c","status":"failed","rawOutput":"no\nsuch"}));
        assert_eq!(result(&events), Some((false, Some("no\nsuch".into()))));
    }

    #[test]
    fn a_call_is_shown_once_its_input_is_there() {
        // OpenCode: the working directory first, the command later
        let mut parser = parser();
        assert!(parser.update(&json!({"sessionUpdate":"tool_call","toolCallId":"s","title":"shell","kind":"execute","status":"pending","rawInput":{"cwd":"/w"}})).is_empty());
        let events = parser.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"s","status":"in_progress","kind":"execute","title":"ls","rawInput":{"command":"ls","cwd":"/w"}}));
        assert_eq!(rows(&events), [("Bash".into(), "ls".into(), None)]);
    }

    #[test]
    fn a_failure_in_a_message_is_no_answer() {
        let mut parser = parser();
        let text = "\n⚠ agent executor error: generating: Error 400, Message: API key not valid., Details: [map[x]]\n";
        assert!(parser.update(&json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}})).is_empty());
        assert_eq!(parser.failure.as_deref(), Some("generating: Error 400, Message: API key not valid."));
    }

    #[test]
    fn an_edit_of_two_files_is_two_rows() {
        let mut parser = parser();
        let diff = |path: &str| json!({"type":"diff","path":path,"oldText":"a\nb","newText":"a\nc"});
        let events = parser.update(&json!({"sessionUpdate":"tool_call","toolCallId":"e","title":"patch","kind":"edit","status":"completed","content":[diff("x.rs"), diff("/w/y.rs")]}));
        assert_eq!(rows(&events), [("Edit".into(), "/w/x.rs".into(), Some((1, 1))), ("Edit".into(), "/w/y.rs".into(), Some((1, 1)))]);
        let ids: Vec<_> = events.iter().filter_map(|event| if let ClaudeEvent::ToolResult { id, .. } = event { id.clone() } else { None }).collect();
        assert_eq!(ids, ["e", "e#1"]);
    }

    #[test]
    fn tools_of_an_mcp_server_have_one_name() {
        for title in ["mcp__tandom__browser_click", "tandom-browser_click", "tandom/browser_click"] {
            let events = parser().update(&json!({"sessionUpdate":"tool_call","toolCallId":"m","title":title,"kind":"other","status":"pending","rawInput":{"ref":"e1"}}));
            assert_eq!(rows(&events)[0].0, "mcp__tandom__browser_click", "{title}");
        }
        // a sentence that starts with the name is no tool
        let events = parser().update(&json!({"sessionUpdate":"tool_call","toolCallId":"m","title":"tandom: browser click","kind":"other","rawInput":{"a":1}}));
        assert_eq!(rows(&events)[0].0, "tandom: browser click");
    }

    #[test]
    fn the_plan_is_the_task_list_and_its_tool_is_no_row() {
        let mut parser = parser();
        assert!(parser.update(&json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"TodoList","kind":"other","status":"completed","rawInput":{"todos":[]}})).is_empty());
        let events = parser.update(&json!({"sessionUpdate":"plan","entries":[{"content":"one","status":"in_progress"},{"content":"two","status":"pending"}]}));
        let [ClaudeEvent::Todo(TodoStep::Replace(todos))] = &events[..] else { panic!("{events:?}") };
        assert_eq!((todos.len(), todos[0].status, todos[1].text.as_str()), (2, TodoStatus::InProgress, "two"));
    }

    #[test]
    fn the_mode_decides_the_same_for_every_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let work = std::fs::canonicalize(tmp.path()).unwrap().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink("/etc", work.join("link")).unwrap();
        std::os::unix::fs::symlink("/nowhere/at/all", work.join("dead")).unwrap();
        let call = |kind: &str, path: &str| Call { kind: kind.into(), paths: vec![work.join(path).to_string_lossy().into_owned()], ..Call::default() };
        let decide = |mode: &str, call: &Call, name: &str| decide(mode, call, name, &work, std::slice::from_ref(&work));
        let edit = call("edit", "new/a.rs");
        let run = call("execute", ".");
        assert_eq!([ASK_MODE, EDITS_MODE, PLAN_MODE, FULL_ACCESS_MODE].map(|mode| decide(mode, &edit, "Edit")), [Decision::Ask, Decision::Allow, Decision::Reject, Decision::Allow]);
        assert_eq!([ASK_MODE, EDITS_MODE, PLAN_MODE, FULL_ACCESS_MODE].map(|mode| decide(mode, &run, "Bash")), [Decision::Ask, Decision::Ask, Decision::Reject, Decision::Allow]);
        // edits outside the worktree, also through a link, are asked about
        for path in ["../b.rs", "/etc/hosts", "link/hosts", "dead"] {
            assert_eq!(decide(EDITS_MODE, &call("edit", path), "Edit"), Decision::Ask, "{path}");
        }
        assert_eq!(decide(EDITS_MODE, &Call { kind: "edit".into(), ..Call::default() }, "Edit"), Decision::Ask);
        // Tandom's own tools: looking always runs, the rest is up to the mode
        let other = Call { kind: "other".into(), ..Call::default() };
        let own = |tool: &str| [ASK_MODE, EDITS_MODE, PLAN_MODE, FULL_ACCESS_MODE].map(|mode| decide(mode, &other, &format!("mcp__tandom__{tool}")));
        assert_eq!(own("files_list"), [Decision::Allow; 4]);
        assert_eq!(own("browser_click"), [Decision::Ask, Decision::Allow, Decision::Reject, Decision::Allow]);
        let fetch = Call { kind: "fetch".into(), ..Call::default() };
        assert_eq!(decide(PLAN_MODE, &fetch, "mcp__tandom__browser_navigate"), Decision::Reject);
        assert_eq!(own("terminal_run"), [Decision::Ask, Decision::Ask, Decision::Reject, Decision::Allow]);
    }

    #[test]
    fn several_ways_to_say_yes_are_a_question() {
        let option = |id: &str, name: &str, kind: &str| json!({"optionId":id,"name":name,"kind":kind});
        let ask = |options: Vec<Value>| json!({"options":options,"toolCall":{"content":[{"type":"content","content":{"type":"text","text":"Which?"}}]}});
        let (question, answers) = question_of(&ask(vec![option("q0", "A", "allow_once"), option("q1", "B", "allow_once"), option("s", "Skip", "reject_once")]), "x").unwrap();
        assert_eq!((question.question.as_str(), question.options.len(), answers[1].1.as_str()), ("Which?", 2, "q1"));
        assert!(question_of(&ask(vec![option("y", "Yes", "allow_once"), option("a", "Always", "allow_always"), option("n", "No", "reject_once")]), "x").is_none());
    }

    #[test]
    fn options_may_come_in_groups() {
        let mut config = Config::default();
        config.read(&json!({"configOptions":[
            {"id":"model","category":"model","currentValue":"a","options":[{"group":"g","name":"G","options":[{"value":"a","name":"A"}]},{"value":"b","name":"B"}]},
            {"id":"t","category":"thought_level","currentValue":"high","options":[{"value":"low","name":"Low"},{"value":"high","name":"High"}]}]}));
        assert_eq!(config.models().into_iter().map(|model| model.label).collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!((config.efforts(), config.current("model")), (vec!["low".to_string(), "high".to_string()], Some("a")));
    }

    #[test]
    fn the_history_leaves_the_instructions_out() {
        let mut transcript = Transcript { parser: parser(), ..Transcript::default() };
        let said = |kind: &str, text: &str| json!({"sessionUpdate":kind,"content":{"type":"text","text":text}});
        for update in [
            said("user_message_chunk", "fix it"),
            said("user_message_chunk", &format!("\n\n{}\nbe nice\n{}", INSTRUCTIONS.0, INSTRUCTIONS.1)),
            said("agent_message_chunk", "Do"),
            said("agent_message_chunk", "ne"),
            json!({"sessionUpdate":"tool_call","toolCallId":"1","title":"Bash","kind":"execute","status":"in_progress","rawInput":{"command":"ls"}}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"1","status":"completed","rawOutput":"x"}),
            said("user_message_chunk", "thanks"),
        ] {
            transcript.update(&update);
        }
        let tool = TranscriptItem::Tool { name: "Bash".into(), summary: "ls".into(), ok: true, detail: Some("ls".into()), output: Some("x".into()) };
        assert_eq!(transcript.finish(), [TranscriptItem::User("fix it".into()), TranscriptItem::Assistant("Done".into()), tool, TranscriptItem::User("thanks".into())]);
    }

    #[test]
    fn the_stored_sessions_of_the_folder_are_listed() {
        let answer = json!({"sessions":[
            {"sessionId":"a","cwd":"/w","title":"do the thing","updatedAt":"2026-12-24T20:04:25.276Z"},
            {"sessionId":"b","cwd":"/other","title":"x"},
            {"sessionId":"c","cwd":"/w","title":""}]});
        let found = sessions_in(Provider::Kimi, Path::new("/w"), &answer);
        assert_eq!(found.iter().map(|s| (s.id.as_str(), s.title.as_str(), s.modified_unix)).collect::<Vec<_>>(), [("a", "do the thing", 1_798_142_665)]);
        assert_eq!(unix_time("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        assert_eq!(unix_time("yesterday"), None);
    }

    /// An agent as a shell script: it asks before a command, and reports what was answered.
    const FAKE: &str = r#"#!/bin/sh
id() { printf '%s' "$1" | sed 's/.*"id":\([0-9]*\).*/\1/'; }
say() { printf '%s\n' "$1"; }
update() { say '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":'"$1"'}}'; }
MODES='"configOptions":[{"id":"mode","category":"mode","currentValue":"yolo","options":[{"value":"default","name":"D"},{"value":"plan","name":"P"}]}]'
while read -r line; do
  printf '%s\n' "$line" >> "$0.log"
  case "$line" in
    *'"initialize"'*) say '{"jsonrpc":"2.0","id":'$(id "$line")',"result":{"agentCapabilities":{"loadSession":true}}}' ;;
    *'"session/new"'*) say '{"jsonrpc":"2.0","id":'$(id "$line")',"result":{"sessionId":"s1",'"$MODES"'}}' ;;
    *'"session/load"'*) update '{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old"}}'
      say '{"jsonrpc":"2.0","id":'$(id "$line")',"result":{'"$MODES"'}}' ;;
    *'"session/set_config_option"'*) say '{"jsonrpc":"2.0","id":'$(id "$line")',"result":{}}' ;;
    *'"session/cancel"'*) say '{"jsonrpc":"2.0","id":'$turn',"result":{"stopReason":"cancelled"}}' ;;
    *'"session/prompt"'*) turn=$(id "$line")
      case "$line" in
        *crash*) echo 'out of memory' >&2; exit 3 ;;
        *wait*) ;;
        *) say '{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":{"toolCallId":"c","title":"Bash","kind":"execute","rawInput":{"command":"ls"}},"options":[{"optionId":"yes","kind":"allow_once","name":"Yes"},{"optionId":"no","kind":"reject_once","name":"No"}]}}' ;;
      esac ;;
    *'"optionId":"yes"'*) update '{"sessionUpdate":"tool_call_update","toolCallId":"c","status":"completed","rawOutput":"files"}'
      say '{"jsonrpc":"2.0","id":'$turn',"result":{"stopReason":"end_turn"}}' ;;
    *'"optionId":"no"'*) update '{"sessionUpdate":"tool_call_update","toolCallId":"c","status":"failed"}'
      say '{"jsonrpc":"2.0","id":'$turn',"result":{"stopReason":"end_turn"}}' ;;
  esac
done
"#;

    #[test]
    fn deletes_only_with_an_agent_that_can() {
        let dir = tempfile::tempdir().unwrap();
        let ids = HashSet::from(["s1".to_string()]);
        let delete = |name: &str, script: &str| {
            let program = dir.path().join(name);
            crate::test_support::write_program(&program, script);
            let errors = delete_sessions(agent(Provider::Kimi).unwrap(), Some(&program), dir.path(), &ids);
            (errors, std::fs::read_to_string(dir.path().join(format!("{name}.log"))).unwrap())
        };
        let (errors, log) = delete("cannot", FAKE);
        assert_eq!(errors.len(), 1);
        assert!(!log.contains("session/delete"));

        let able = FAKE
            .replace(r#""loadSession":true"#, r#""loadSession":true,"sessionCapabilities":{"delete":{}}"#)
            .replace(r#"*'"session/set_config_option"'*)"#, r#"*'"session/delete"'*)"#);
        let (errors, log) = delete("can", &able);
        assert_eq!(errors, Vec::<String>::new());
        assert!(log.lines().any(|line| line.contains("session/delete") && line.contains(r#""sessionId":"s1""#)));
    }

    struct Fake {
        dir: tempfile::TempDir,
        session: Session,
        events: std::sync::mpsc::Receiver<ClaudeEvent>,
    }

    fn fake(mode: &str, resume: Option<&str>) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("agent");
        crate::test_support::write_program(&program, FAKE);
        let options = ClaudeOptions {
            provider: Provider::Kimi,
            program: Some(program),
            permission_mode: Some(mode.into()),
            resume: resume.map(String::from),
            system_prompt_addition: Some("be nice".into()),
            ..Default::default()
        };
        let (sender, events) = channel();
        let sender = Mutex::new(sender);
        let session = Session::start(dir.path(), &options, move |event| drop(lock(&sender).send(event))).unwrap();
        Fake { dir, session, events }
    }

    impl Fake {
        /// The events up to and including the first that `last` is true for.
        fn until(&self, last: impl Fn(&ClaudeEvent) -> bool) -> Vec<ClaudeEvent> {
            let mut seen = Vec::new();
            loop {
                let event = self.events.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("only got {seen:?}"));
                seen.push(event);
                if last(&seen[seen.len() - 1]) {
                    return seen;
                }
            }
        }

        fn turn(&self) -> Vec<ClaudeEvent> {
            self.until(|event| matches!(event, ClaudeEvent::Done { .. }))
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("agent.log")).unwrap()
        }
    }

    fn done(events: &[ClaudeEvent]) -> bool {
        matches!(events.last(), Some(ClaudeEvent::Done { ok: true, .. }))
    }

    #[test]
    fn a_turn_asks_and_goes_on_with_the_answer() {
        let fake = fake(ASK_MODE, None);
        fake.session.send("go", &[]).unwrap();
        let events = fake.until(|event| matches!(event, ClaudeEvent::PermissionRequest { .. }));
        assert!(events.contains(&ClaudeEvent::SessionStarted { session_id: "s1".into(), model: None }));
        let Some(ClaudeEvent::PermissionRequest { request_id, tool_name, summary, input, .. }) = events.last() else { panic!() };
        assert_eq!((tool_name.as_str(), summary.as_str()), ("Bash", "ls"));
        assert!(fake.session.send("more", &[]).is_err());
        fake.session.respond_permission(request_id, true, input);
        let events = fake.turn();
        assert_eq!(result(&events), Some((true, Some("files".into()))));
        assert!(done(&events));
        // it was in a mode that does not ask: that is changed before the prompt
        let log = fake.log();
        assert!(log.find(r#""value":"default""#).unwrap() < log.find("session/prompt").unwrap());
        // the instructions go along once
        fake.session.set_permission_mode(Some(FULL_ACCESS_MODE.into()));
        fake.session.send("again", &[]).unwrap();
        assert!(done(&fake.turn()));
        assert_eq!(fake.log().matches("be nice").count(), 1);
    }

    #[test]
    fn plan_only_uses_the_plan_mode_and_refuses_the_rest() {
        let fake = fake(PLAN_MODE, None);
        fake.session.send("go", &[]).unwrap();
        let events = fake.turn();
        assert!(matches!(events.last(), Some(ClaudeEvent::Done { ok: true, denied_tools, .. }) if denied_tools == &["Bash"]), "{events:?}");
        assert!(fake.log().contains(r#""value":"plan""#));
    }

    #[test]
    fn a_stopped_turn_ends_without_an_error() {
        let fake = fake(ASK_MODE, None);
        fake.session.send("wait", &[]).unwrap();
        fake.until(|event| matches!(event, ClaudeEvent::SessionStarted { .. }));
        std::thread::sleep(Duration::from_millis(300));
        fake.session.stop();
        assert_eq!(fake.turn(), [ClaudeEvent::Done { ok: false, cost_usd: None, denied_tools: Vec::new() }]);
    }

    #[test]
    fn after_a_crash_the_next_prompt_resumes() {
        let fake = fake(FULL_ACCESS_MODE, None);
        fake.session.send("crash", &[]).unwrap();
        let events = fake.turn();
        assert!(events.contains(&ClaudeEvent::Error("Kimi Code exited: out of memory".into())), "{events:?}");
        fake.session.send("go", &[]).unwrap();
        let events = fake.turn();
        assert!(done(&events) && events.contains(&ClaudeEvent::ProcessReplaced), "{events:?}");
        assert!(fake.log().contains("session/load"));
    }

    #[test]
    fn a_resumed_conversation_is_not_repeated() {
        let fake = fake(FULL_ACCESS_MODE, Some("s1"));
        fake.session.send("go", &[]).unwrap();
        let events = fake.turn();
        assert!(done(&events));
        assert!(!events.contains(&ClaudeEvent::TextDelta("old".into())));
    }

    /// Runs whole turns in the CLIs on the PATH, against whatever model they are set up for:
    /// `TANDOM_ACP_PROMPT=... cargo test -p tandom_core real_agents -- --ignored --nocapture`.
    #[test]
    #[ignore = "runs the installed agents"]
    fn real_agents() {
        let prompt = std::env::var("TANDOM_ACP_PROMPT").unwrap_or_else(|_| "Say hello".into());
        let modes = std::env::var("TANDOM_ACP_MODE").unwrap_or_else(|_| FULL_ACCESS_MODE.into());
        refresh_models(true);
        for agent in AGENTS.iter().filter(|agent| agent.provider.find_program().is_some()) {
            let provider = agent.provider;
            println!("==== {} models {:?} efforts {:?}", provider.name(), listed_models(provider), listed_efforts(provider));
            let dir = tempfile::tempdir().unwrap();
            let mut id = None;
            for prompt in [prompt.as_str(), "Say hello"] {
                let options = ClaudeOptions { provider, permission_mode: Some(modes.clone()), resume: id.clone(), add_dirs: vec![std::env::temp_dir()], system_prompt_addition: Some("be nice".into()), ..Default::default() };
                let (sender, events) = channel();
                let sender = Mutex::new(sender);
                let session = Session::start(dir.path(), &options, move |event| drop(lock(&sender).send(event))).unwrap();
                session.send(prompt, &[]).unwrap();
                while let Ok(event) = events.recv_timeout(Duration::from_secs(90)) {
                    if !matches!(event, ClaudeEvent::Commands(_)) {
                        println!("{event:?}");
                    }
                    match event {
                        ClaudeEvent::PermissionRequest { request_id, input, .. } => session.respond_permission(&request_id, true, &input),
                        ClaudeEvent::Questions { request_id, input, questions, .. } => {
                            session.answer_questions(&request_id, &input, Some(&[(questions[0].question.clone(), "something else".into())]))
                        }
                        ClaudeEvent::Done { .. } => break,
                        _ => {}
                    }
                }
                id = session.session_id();
            }
            println!("-- files {:?}", std::fs::read_dir(dir.path()).unwrap().flatten().map(|entry| entry.file_name()).collect::<Vec<_>>());
            println!("-- history {:?}", list_past_sessions(dir.path()));
            println!("-- transcript {:?}", id.map(|id| load_transcript(provider, dir.path(), &id)));
            println!("-- once {:?}", ask_once(provider, None, "Say hello", Duration::from_secs(60)));
        }
    }
}
