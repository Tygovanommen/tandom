//! Tandom's own MCP server: lets the agent use the app's browser tabs and read its terminals.
//!
//! An agent can already open a page in the in-app browser ([`crate::browser_shim`]), but not
//! see or use it. With these tools it can open a page, read it, click, type, take a screenshot,
//! read the console and failed requests, and read what a dev server prints in a terminal tab:
//! check a frontend change itself instead of asking the user to look. It can also put a file or
//! its changes in front of the user, in the editor, and open, make, close and finish the
//! workspaces and worktrees of the app.
//!
//! # How it is wired
//!
//! The CLI starts MCP servers as child processes that speak JSON-RPC over stdin/stdout. The
//! browser and the terminals live in the app, so the child is a thin pipe:
//!
//! - The app calls [`serve`] once at startup: it listens on a Unix socket in the user's own
//!   temp folder (`$TMPDIR`, mode 0700 on macOS) and remembers a random token.
//! - Every session gets one more MCP server, [`SERVER_NAME`], from [`server_config`]: this app's
//!   own program with [`BRIDGE_ARG`], the socket, the token and the worktree folder in its
//!   environment.
//! - That process ([`run_bridge`]) connects, sends a hello line with the token and the folder,
//!   then copies stdin to the socket and the socket to stdout, line by line.
//! - The app answers the MCP messages itself ([`handle_message`]): `initialize`, `tools/list`,
//!   `tools/call`, `ping`. A tool call goes to the UI through the `on_call` callback with a
//!   [`Replier`]; the connection's thread waits for the answer (at most [`CALL_TIMEOUT`]).
//!
//! The folder tells the app which worktree's tabs a call is about: the CLI runs in it.
//!
//! # Permissions
//!
//! The session's permission mode counts for these tools as for the agent's own:
//!
//! - Plan only (Codex: Read only): the [`READ_ONLY`] tools, nothing else ([`Access::Look`]).
//! - Manual, Ask first, Auto: the [`READ_ONLY`] tools run; the rest is asked, or decided by Claude Code.
//! - Accept edits: [`AUTO_ALLOWED`] runs (also clicking, typing, showing a file: asking for every
//!   click would make the tools useless). `browser_evaluate` (any script in the page), the
//!   [`COMMAND_TOOLS`] and the [`WORKSPACE_TOOLS`] are asked.
//! - Full access: everything runs.
//!
//! What runs without asking is told to the agent ([`allowed_tools_arg`]) or answered for it
//! (`acp.rs`). What a session may not do at all is held here, whatever the agent does: a bridge
//! shows a token, and the app knows by it which [`Access`] the connection has ([`limited`]). Codex
//! can not ask and runs every tool it is given, and a command in one of our terminals is outside
//! its sandbox: sandboxed it gets [`Access::NoCommands`]. An agent whose process outlives a change
//! of mode gets a token with a switch ([`switched`]).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use serde_json::{json, Value};

use crate::state::McpServerConfig;

/// What the server is called: its tools reach Claude as `mcp__tandom__<tool>`.
pub const SERVER_NAME: &str = "tandom";
/// The argument that makes this app's program the bridge ([`run_bridge`]) instead of the app.
pub const BRIDGE_ARG: &str = "--mcp-bridge";
const SOCKET_VAR: &str = "TANDOM_MCP_SOCKET";
const TOKEN_VAR: &str = "TANDOM_MCP_TOKEN";
const DIR_VAR: &str = "TANDOM_MCP_DIR";
/// How long one tool call may take in the app before the agent is told it did not answer.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The MCP versions this server speaks, oldest first; the client's choice when it is one of
/// them, else the newest.
const PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

/// Tools that only look: they change nothing, on the user's screen neither. All a session that
/// plans has, and what runs without asking in every mode.
pub const READ_ONLY: &[&str] = &[
    "browser_tabs",
    "browser_snapshot",
    "browser_screenshot",
    "browser_console",
    "browser_network",
    "browser_wait_for",
    "terminal_tabs",
    "terminal_read",
    "files_list",
    "workspace_list",
];

/// What a session may do with the tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// The [`READ_ONLY`] tools.
    Look,
    /// Without the [`COMMAND_TOOLS`] and [`WORKSPACE_TOOLS`].
    NoCommands,
    All,
}

impl Access {
    fn allows(self, tool: &str) -> bool {
        match self {
            Access::Look => READ_ONLY.contains(&tool),
            Access::NoCommands => !COMMAND_TOOLS.contains(&tool) && !WORKSPACE_TOOLS.contains(&tool),
            Access::All => true,
        }
    }
}

/// The answer to a tool a planning session may not use.
const LOOK_ONLY: &str = "This session only plans: its permission mode lets you look with Tandom's tools, not change or control anything. Put it in your plan.";

/// Tools that run without asking when edits do: they read, or do what a user does with the mouse and keys.
pub const AUTO_ALLOWED: &[&str] = &[
    "browser_tabs",
    "browser_open",
    "browser_navigate",
    "browser_snapshot",
    "browser_screenshot",
    "browser_console",
    "browser_network",
    "browser_resize",
    "browser_record",
    "browser_close",
    "browser_click",
    "browser_type",
    "browser_select",
    "browser_fill_form",
    "browser_press_key",
    "browser_scroll",
    "browser_wait_for",
    "terminal_tabs",
    "terminal_read",
    "files_list",
    "files_reveal",
    "editor_open",
    "diff_open",
    "workspace_list",
    "worktree_open",
];

/// Tools that act on the user's shell: they ask first, and a sandboxed agent does not get them.
pub const COMMAND_TOOLS: &[&str] = &["terminal_run", "terminal_input", "terminal_stop"];

/// Tools that change which workspaces and worktrees there are. They reach outside the agent's own
/// worktree (and a new one runs its setup commands), so they are treated as [`COMMAND_TOOLS`].
pub const WORKSPACE_TOOLS: &[&str] = &["workspace_open", "workspace_close", "worktree_create", "worktree_finish"];

/// The keys `terminal_input` presses, as the terminal names them.
pub const INPUT_KEYS: &[&str] = &["enter", "escape", "tab", "space", "backspace", "up", "down", "left", "right", "ctrl+d"];

/// What the server tells the agent about itself (MCP `instructions`).
const INSTRUCTIONS: &str = "Tandom is the app the user runs you in. These tools use its in-app browser tabs and terminal tabs \
of the worktree you work in, which the user sees too. Use them to check a frontend change yourself instead of asking \
the user to look: open the page (browser_open), read it (browser_snapshot gives the text and [eN] refs of the \
elements to click or type into), act on it, and look at browser_console for errors and failed requests and at browser_network for what the \
page's requests sent and got. A \
screenshot (browser_screenshot) shows how it looks. A dev server the user started runs in a terminal tab: \
terminal_read shows what it printed. When the user names a file or folder without its path, look in the file \
explorer first (files_list: what they see there); search only when it is not there. files_reveal selects it in the \
explorer for them. When the user asks where something is or wants to see it, editor_open shows \
them a file at a line and diff_open its changes; do not open what they did not ask to see. In Tandom a project is a \
workspace, and each ticket in it a worktree: workspace_list lists them all, and worktree_open puts one on the user's \
screen when they ask for it.";
/// More of [`INSTRUCTIONS`], unless the user turned the videos off.
const RECORD_INSTRUCTIONS: &str = " Once a change that can be seen in the page works, record a short demo of it with \
browser_record, without being asked: the user's pull request then shows it.";
/// Instead of [`INSTRUCTIONS`], for a session that only plans.
const LOOK_INSTRUCTIONS: &str = "Tandom is the app the user runs you in. This session only plans, so these tools let you look at \
what the user has open in the worktree you work in, and change or control nothing: browser_tabs, browser_snapshot, \
browser_screenshot, browser_console and browser_network read its in-app browser tabs, terminal_read shows what a \
terminal tab printed (a dev server, say), and workspace_list lists the projects (workspaces) and their worktrees. When the \
user names a file or folder without its path, look in the file explorer first (files_list: what they see there); search \
only when it is not there.";
/// For every session. A search through the whole home folder also reads ~/Music and ~/Pictures, and
/// macOS then asks the user whether Tandom, which started the agent, may do that.
const SEARCH_INSTRUCTIONS: &str = " Do not search all of / or ~ (find, grep -r): it is slow, and macOS then asks the user to give \
Tandom access to their music, photos and other private folders. Search the project, or the specific folder you need, \
such as ~/.cargo.";
/// The same about [`COMMAND_TOOLS`], for an agent that has them.
const COMMAND_INSTRUCTIONS: &str = " Start a dev server, a watcher or another long-running command the user should see with \
terminal_run instead of in the background of your own shell: it runs in a terminal tab, outlives your turn, and \
the user can stop it. When it asks something, answer with terminal_input. First look in terminal_tabs whether it runs already. To restart one: terminal_stop, then \
terminal_run. Run short commands (tests, git, builds) in your own shell. When the user asks for it, workspace_open and \
workspace_close open and close a project, worktree_create makes a worktree (use it instead of git worktree add: it \
also copies .env files and runs the setup), and worktree_finish removes one.";

/// A tool call for the app: which tool, with what, for the worktree in `dir`.
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// The folder the agent runs in (the worktree folder).
    pub dir: PathBuf,
    pub name: String,
    /// The tool's arguments, an object.
    pub args: Value,
}

/// A part of a tool's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Text(String),
    /// `media_type` is `image/png` or `image/jpeg`.
    Image { media_type: String, data: Vec<u8> },
}

/// A tool's answer. `is_error`: the call failed, and the text says why.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolReply {
    pub content: Vec<Content>,
    pub is_error: bool,
}

impl ToolReply {
    pub fn text(text: impl Into<String>) -> ToolReply {
        ToolReply { content: vec![Content::Text(text.into())], is_error: false }
    }

    pub fn error(text: impl Into<String>) -> ToolReply {
        ToolReply { content: vec![Content::Text(text.into())], is_error: true }
    }
}

/// Hands the answer of one [`ToolCall`] back to the waiting connection. Dropping it unanswered
/// tells the agent the app could not do it.
pub struct Replier(mpsc::SyncSender<ToolReply>);

impl Replier {
    pub fn send(self, reply: ToolReply) {
        let _ = self.0.send(reply);
    }
}

type OnCall = Arc<dyn Fn(ToolCall, Replier) + Send + Sync>;

/// The socket the app listens on and the tokens a bridge can show.
struct Serving {
    socket: PathBuf,
    tokens: Tokens,
}

/// A bridge must show one of these; which one says what [`Access`] it has.
#[derive(Clone)]
struct Tokens {
    all: String,
    without_commands: String,
    look: String,
}

impl Tokens {
    fn of(&self, access: Access) -> &str {
        match access {
            Access::All => &self.all,
            Access::NoCommands => &self.without_commands,
            Access::Look => &self.look,
        }
    }
}

/// Whether agents may record demos ([`crate::state::UiSettings::pull_videos`]).
static RECORDS: AtomicBool = AtomicBool::new(true);

pub fn set_records(on: bool) {
    RECORDS.store(on, Ordering::SeqCst);
}

pub fn records() -> bool {
    RECORDS.load(Ordering::SeqCst)
}

static SERVING: OnceLock<Serving> = OnceLock::new();

/// The tokens of [`switched`], each with its session's switch; gone when the session is.
static SWITCHES: Mutex<Vec<(String, Weak<AtomicBool>)>> = Mutex::new(Vec::new());

/// What a connection may do.
struct Grant {
    access: Access,
    /// While on, only [`Access::Look`], whatever `access` says.
    look_only: Option<Arc<AtomicBool>>,
}

impl Grant {
    /// `call`, unless the switch forbids it.
    fn run(&self, call: ToolCall, run: impl Fn(ToolCall) -> ToolReply) -> ToolReply {
        if self.look_only.as_ref().is_some_and(|on| on.load(Ordering::SeqCst)) && !Access::Look.allows(&call.name) {
            return ToolReply::error(LOOK_ONLY);
        }
        run(call)
    }
}

/// Starts listening for bridges; `on_call` gets every tool call (on a connection's thread: hand
/// it to the UI and return). Only the first call does anything. Unix only.
pub fn serve(on_call: impl Fn(ToolCall, Replier) + Send + Sync + 'static) -> Result<(), String> {
    #[cfg(unix)]
    {
        if SERVING.get().is_some() {
            return Ok(());
        }
        use std::os::unix::net::UnixListener;
        let socket = std::env::temp_dir().join(format!("tandom-mcp-{}.sock", std::process::id()));
        // A Unix socket's path may be about 100 bytes at most.
        if socket.as_os_str().len() > 100 {
            return Err(format!("The path for Tandom's tool socket is too long: {}", socket.display()));
        }
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).map_err(|e| format!("Could not listen on {}: {e}", socket.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
        }
        let token = || random_token().ok_or("No randomness for the tool socket's token");
        let tokens = Tokens { all: token()?, without_commands: token()?, look: token()? };
        let on_call: OnCall = Arc::new(on_call);
        let expected = tokens.clone();
        std::thread::Builder::new()
            .name("app-tools".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let on_call = on_call.clone();
                    let expected = expected.clone();
                    let _ = std::thread::Builder::new().name("app-tools-conn".into()).spawn(move || connection(stream, &expected, on_call));
                }
            })
            .map_err(|e| format!("Could not start the tool server: {e}"))?;
        let _ = SERVING.set(Serving { socket, tokens });
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = on_call;
        Err("Tandom's tools need a Unix socket".into())
    }
}

/// Removes the socket file; for when the app quits.
pub fn stop_serving() {
    if let Some(serving) = SERVING.get() {
        let _ = std::fs::remove_file(&serving.socket);
    }
}

/// The MCP server to add to a session that runs in `dir`: this program as the bridge. `None`
/// when the app does not serve (yet), or its own program can not be found. It has every tool; see
/// [`limited`].
pub fn server_config(dir: &Path) -> Option<McpServerConfig> {
    let serving = SERVING.get()?;
    let program = std::env::current_exe().ok()?;
    let mut env = std::collections::BTreeMap::new();
    env.insert(SOCKET_VAR.to_string(), serving.socket.display().to_string());
    env.insert(TOKEN_VAR.to_string(), serving.tokens.all.clone());
    env.insert(DIR_VAR.to_string(), dir.display().to_string());
    Some(McpServerConfig {
        name: SERVER_NAME.to_string(),
        command: program.display().to_string(),
        args: vec![BRIDGE_ARG.to_string()],
        env,
        enabled: true,
    })
}

/// `servers` for a session with `access`: Tandom's own gives no more than that. Any other server
/// is left as it is.
pub fn limited(servers: &[McpServerConfig], access: Access) -> Vec<McpServerConfig> {
    let mut servers = servers.to_vec();
    if let Some(serving) = SERVING.get() {
        servers.iter_mut().for_each(|server| swap_token(server, &serving.tokens, serving.tokens.of(access)));
    }
    servers
}

/// `servers` for an agent whose process stays when the user chooses another permission mode: it is
/// shown every tool, and while `look_only` is on, Tandom's own refuses all but [`READ_ONLY`].
pub fn switched(servers: &[McpServerConfig], look_only: &Arc<AtomicBool>) -> Vec<McpServerConfig> {
    let Some(serving) = SERVING.get() else {
        return servers.to_vec();
    };
    let Some(token) = random_token() else {
        return limited(servers, Access::Look);
    };
    let mut switches = SWITCHES.lock().unwrap_or_else(|e| e.into_inner());
    switches.retain(|(_, switch)| switch.strong_count() > 0);
    switches.push((token.clone(), Arc::downgrade(look_only)));
    let mut servers = servers.to_vec();
    servers.iter_mut().for_each(|server| swap_token(server, &serving.tokens, &token));
    servers
}

/// Gives `server` another token when it is Tandom's own.
fn swap_token(server: &mut McpServerConfig, tokens: &Tokens, to: &str) {
    if let Some(token) = server.env.get_mut(TOKEN_VAR).filter(|token| **token == tokens.all) {
        *token = to.to_string();
    }
}

/// The `--allowedTools` value for `tools`: `mcp__tandom__browser_tabs,...`.
pub fn allowed_tools_arg(tools: &[&str]) -> String {
    tools.iter().map(|tool| format!("mcp__{SERVER_NAME}__{tool}")).collect::<Vec<_>>().join(",")
}

/// The `--disallowedTools` value: the files in which the in-app browser keeps password managers'
/// data, cookies and what sites store. The CLI holds its own file tools to it in every permission
/// mode, and the shell commands it recognises; a script can still read them.
pub(crate) fn disallowed_tools_arg() -> String {
    // the app's bundle, and a binary without one
    ["io.github.tygovanommen.tandom", "tandom"]
        .iter()
        .flat_map(|app| [format!("WebKit/{app}/**"), format!("HTTPStorages/{app}/**"), format!("HTTPStorages/{app}.binarycookies")])
        .flat_map(|path| ["Read", "Edit"].map(|tool| format!("{tool}(~/Library/{path})")))
        .collect::<Vec<_>>()
        .join(",")
}

pub(crate) fn random_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// One bridge: checks its hello line, then answers its messages until it hangs up.
#[cfg(unix)]
fn connection(stream: std::os::unix::net::UnixStream, tokens: &Tokens, on_call: OnCall) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(stream));
    let mut lines = BufReader::new(read_half).lines();
    let Some(Ok(hello)) = lines.next() else {
        return;
    };
    let Some((dir, grant)) = check_hello(&hello, tokens) else {
        return;
    };
    let grant = Arc::new(grant);
    for line in lines {
        let Ok(line) = line else {
            break;
        };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            write_message(&writer, &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Parse error" } }));
            continue;
        };
        if message.get("method").and_then(Value::as_str) == Some("tools/call") {
            // A call may take a while (a page loading): others are answered meanwhile.
            let (writer, dir, on_call, grant) = (writer.clone(), dir.clone(), on_call.clone(), grant.clone());
            let _ = std::thread::Builder::new().name("app-tools-call".into()).spawn(move || {
                if let Some(answer) = handle_message(&message, &dir, grant.access, &|call| grant.run(call, |call| ask_app(&on_call, call))) {
                    write_message(&writer, &answer);
                }
            });
        } else if let Some(answer) = handle_message(&message, &dir, grant.access, &|_| ToolReply::error("unreachable")) {
            write_message(&writer, &answer);
        }
    }
}

/// The folder of a bridge's hello line `{"token": ..., "dir": ...}`, when its token is right, and
/// what that token gives.
fn check_hello(line: &str, tokens: &Tokens) -> Option<(PathBuf, Grant)> {
    let hello: Value = serde_json::from_str(line).ok()?;
    let given = hello.get("token")?.as_str()?;
    // the same time whatever the token: compare every byte
    let is = |token: &str| given.len() == token.len() && given.bytes().zip(token.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
    let fixed = [Access::All, Access::NoCommands, Access::Look].into_iter().find(|access| is(tokens.of(*access)));
    let grant = match fixed {
        Some(access) => Grant { access, look_only: None },
        None => {
            let switches = SWITCHES.lock().unwrap_or_else(|e| e.into_inner());
            let (_, switch) = switches.iter().find(|(token, _)| is(token))?;
            Grant { access: Access::All, look_only: Some(switch.upgrade()?) }
        }
    };
    Some((PathBuf::from(hello.get("dir")?.as_str()?), grant))
}

#[cfg(unix)]
fn write_message(writer: &Mutex<std::os::unix::net::UnixStream>, message: &Value) {
    let mut line = message.to_string();
    line.push('\n');
    let mut stream = writer.lock().unwrap_or_else(|e| e.into_inner());
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.flush();
}

/// Hands `call` to the app and waits for its answer.
fn ask_app(on_call: &OnCall, call: ToolCall) -> ToolReply {
    let (sender, receiver) = mpsc::sync_channel(1);
    on_call(call, Replier(sender));
    match receiver.recv_timeout(CALL_TIMEOUT) {
        Ok(reply) => reply,
        Err(mpsc::RecvTimeoutError::Timeout) => ToolReply::error("Tandom did not answer in time."),
        Err(mpsc::RecvTimeoutError::Disconnected) => ToolReply::error("Tandom could not do this (its window may be closed)."),
    }
}

/// The answer to one JSON-RPC message of the agent; `None` for a notification. `call` runs a
/// tool call. `access`: which tools this agent has.
pub fn handle_message(message: &Value, dir: &Path, access: Access, call: &dyn Fn(ToolCall) -> ToolReply) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    // notifications (`notifications/initialized`, `notifications/cancelled`) and answers to
    // requests we never make
    let id = id.filter(|_| !method.is_empty())?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let chat = crate::chat_tools::is_chat(dir);
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
            let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).unwrap_or(&PROTOCOL_VERSIONS[PROTOCOL_VERSIONS.len() - 1]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER_NAME, "title": "Tandom", "version": crate::update::CURRENT },
                "instructions": if chat { format!("{}{SEARCH_INSTRUCTIONS}", crate::chat_tools::instructions(access)) } else { instructions(access, records()) },
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            // (a demo is for the pull request of the worktree an agent works in)
            let mut tools = tools_for(access, records() && !chat);
            if chat {
                crate::chat_tools::adapt(&mut tools);
            }
            json!({ "tools": tools })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            // a session that still knows browser_record is told that it was turned off, by the app
            if !tools_for(access, true).iter().any(|tool| tool["name"] == name.as_str()) {
                return Some(error_answer(id, -32602, &format!("Unknown tool: {name}")));
            }
            let args = params.get("arguments").cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
            reply_json(&call(ToolCall { dir: dir.to_path_buf(), name, args }))
        }
        "resources/list" => json!({ "resources": [] }),
        "prompts/list" => json!({ "prompts": [] }),
        _ => return Some(error_answer(id, -32601, &format!("Method not found: {method}"))),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn error_answer(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A [`ToolReply`] as an MCP `CallToolResult`.
fn reply_json(reply: &ToolReply) -> Value {
    use base64::Engine as _;
    let content: Vec<Value> = reply
        .content
        .iter()
        .map(|part| match part {
            Content::Text(text) => json!({ "type": "text", "text": text }),
            Content::Image { media_type, data } => json!({
                "type": "image",
                "mimeType": media_type,
                "data": base64::engine::general_purpose::STANDARD.encode(data),
            }),
        })
        .collect();
    json!({ "content": content, "isError": reply.is_error })
}

/// Which element of the page a tool acts on: its `ref` from a snapshot, a CSS `selector`, or
/// its visible `name`. Shared by the tools that take one.
fn target_properties(required: bool) -> (Value, Option<&'static str>) {
    let what = if required { "The element" } else { "Optionally, an element" };
    let properties = json!({
        "ref": { "type": "string", "description": format!("{what}: its ref from browser_snapshot, e.g. \"e12\".") },
        "selector": { "type": "string", "description": "Or a CSS selector (the first match)." },
        "name": { "type": "string", "description": "Or its visible text or label, e.g. \"Sign in\" (exact match first, else contains)." },
    });
    (properties, required.then_some("Give one of ref, selector or name."))
}

const TAB: &str = "The browser tab's number from browser_tabs. Default: the tab shown, else the last one opened.";

fn instructions(access: Access, records: bool) -> String {
    let record = if records { RECORD_INSTRUCTIONS } else { "" };
    match access {
        Access::All => format!("{INSTRUCTIONS}{record}{SEARCH_INSTRUCTIONS}{COMMAND_INSTRUCTIONS}"),
        Access::NoCommands => format!("{INSTRUCTIONS}{record}{SEARCH_INSTRUCTIONS}"),
        Access::Look => format!("{LOOK_INSTRUCTIONS}{SEARCH_INSTRUCTIONS}"),
    }
}

/// The tools an agent with `access` has.
fn tools_for(access: Access, records: bool) -> Vec<Value> {
    let mut tools = tool_definitions();
    tools.retain(|tool| tool["name"].as_str().is_some_and(|name| access.allows(name) && (records || name != "browser_record")));
    tools
}

/// The tools, as `tools/list` gives them.
pub fn tool_definitions() -> Vec<Value> {
    let tab = json!({ "type": "integer", "description": TAB });
    let with = |extra: Value, target: Option<bool>| -> Value {
        let mut properties = serde_json::Map::new();
        properties.insert("tab".into(), tab.clone());
        if let Some(required) = target {
            let (target, _) = target_properties(required);
            properties.extend(target.as_object().cloned().unwrap_or_default());
        }
        properties.extend(extra.as_object().cloned().unwrap_or_default());
        Value::Object(properties)
    };
    let read_only = json!({ "readOnlyHint": true, "openWorldHint": false });
    let acts = json!({ "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false });
    vec![
        json!({
            "name": "browser_tabs",
            "title": "List browser tabs",
            "description": "The browser tabs open in Tandom for this worktree: number, address, title, whether it is loading and which one is shown.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        }),
        json!({
            "name": "browser_open",
            "title": "Open a page",
            "description": "Opens a web address in a Tandom browser tab and waits until it has loaded. Without tab or new_tab, a tab that already shows the same server (host and port) is reused, else a new tab opens. `localhost:5173` works without http://.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "The address, e.g. http://localhost:5173/login." },
                    "tab": { "type": "integer", "description": "Load it in this tab (its number from browser_tabs)." },
                    "new_tab": { "type": "boolean", "description": "Always open a new tab." },
                },
                "required": ["url"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_navigate",
            "title": "Back, forward or reload",
            "description": "Goes back or forward in a tab's history, or reloads the page, and waits until it has loaded.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "action": { "type": "string", "enum": ["back", "forward", "reload"] } }), None),
                "required": ["action"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_snapshot",
            "title": "Read the page",
            "description": "The page as text: headings, text, images, and every link, button and form field with a ref ([e12]) that browser_click, browser_type and the others take. Also says how many console errors and failed requests the page has. Refs stay the same for an element while the page lives.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "selector": { "type": "string", "description": "Only this part of the page (a CSS selector), for a long page." } }), None),
            },
            "annotations": read_only,
        }),
        json!({
            "name": "browser_screenshot",
            "title": "Screenshot",
            "description": "A picture of the part of the page in view (at most 1600 px wide). Give an element to scroll it into view first.",
            "inputSchema": { "type": "object", "properties": with(json!({}), Some(false)) },
            "annotations": read_only,
        }),
        json!({
            "name": "browser_console",
            "title": "Console and failed requests",
            "description": "What the page logged (console.log/info/warn/error/debug), uncaught errors and unhandled promise rejections, and requests that failed (fetch/XHR status 400+ or no answer, images and scripts that did not load), oldest first, since the page loaded. The last 200 entries are kept.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({
                    "errors_only": { "type": "boolean", "description": "Only errors, warnings and failed requests." },
                    "clear": { "type": "boolean", "description": "Empty the list after reading it, so the next read shows only what is new." },
                }), None),
            },
            "annotations": read_only,
        }),
        json!({
            "name": "browser_network",
            "title": "Requests of the page",
            "description": "The fetch and XMLHttpRequest calls the page made since it loaded (the last 100), also the ones that went well or have no answer yet: number, method, address, status, time and type. With id, one of them in full: what was sent and the text that came back (at most 20000 characters each). Passwords, tokens and secrets are left out, and headers are not kept. Pages, images, scripts and WebSockets are not in it.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({
                    "id": { "type": "integer", "description": "The number of a request in the list: show what it sent and got." },
                    "filter": { "type": "string", "description": "Only requests with this in their method and address, e.g. \"/api/users\" or \"POST\"." },
                    "failed_only": { "type": "boolean", "description": "Only requests with a status of 400 or higher, or no answer." },
                    "clear": { "type": "boolean", "description": "Empty the list after reading it, so the next read shows only what is new." },
                }), None),
            },
            "annotations": read_only,
        }),
        json!({
            "name": "browser_resize",
            "title": "Page width",
            "description": "Makes the page as wide as a phone or tablet (375, 768), to check a responsive layout, or with no width, as wide as its tab again. It can not get wider than the tab. The user sees it too: put it back when you are done.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "width": { "type": "integer", "description": "In CSS pixels, 200 or more. Leave it out for the full width." } }), None),
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_record",
            "title": "Record a demo",
            "description": "Records the page as a short video of your finished change; Tandom puts it in the pull request the user opens. First bring the page to where the demo begins. Then start, do only the few steps that show the change (browser_click, browser_type, browser_scroll: the video has a mouse pointer that goes along, and a line at the top while the page loads), and stop. Waits are cut out. It ends by itself after 2 minutes. A new one replaces your last one. Do not record pages with personal or secret data, or a change that can not be seen.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "action": { "type": "string", "enum": ["start", "stop"] } }), None),
                "required": ["action"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_close",
            "title": "Close a browser tab",
            "description": "Closes a browser tab you opened with browser_open and no longer need. The user's own tabs can not be closed.",
            "inputSchema": {
                "type": "object",
                "properties": { "tab": { "type": "integer", "description": "The tab's number from browser_tabs." } },
                "required": ["tab"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_click",
            "title": "Click",
            "description": "Clicks an element (scrolled into view first), then waits for what it started (a page load) and says where the page is now and what new errors the console got. An element covered by another one (a dialog, an overlay) is not clicked unless force is set.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({
                    "double": { "type": "boolean", "description": "Double-click." },
                    "force": { "type": "boolean", "description": "Click even when another element covers it." },
                }), Some(true)),
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_type",
            "title": "Type text",
            "description": "Types text into a form field or editable element (or the focused one when none is given), replacing what is in it unless clear is false. With submit, presses Enter afterwards (submits the form).",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({
                    "text": { "type": "string", "description": "The text to type." },
                    "clear": { "type": "boolean", "description": "Replace what is in the field (default true)." },
                    "submit": { "type": "boolean", "description": "Press Enter afterwards." },
                }), Some(false)),
                "required": ["text"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_select",
            "title": "Choose in a select",
            "description": "Chooses options in a <select> by their value or text.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "values": { "type": "array", "items": { "type": "string" }, "description": "The options to choose (one, unless it is a multiple select)." } }), Some(true)),
                "required": ["values"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_fill_form",
            "title": "Fill in a form",
            "description": "Fills in a whole form at once with test data that fits each field and belongs together, always of John or Jane Doe and recognisable as a test (name, e-mail, address, dates, choices), and says what each field got. Use it to try out a form, instead of typing into its fields one by one; then change only the fields that need a value of their own with browser_type or browser_select. It leaves what is filled in already, and fills its own data in anew when called again. It does not send the form: click its button. The password is always Tandom-Test-123!, so you can log in with the account later.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "selector": { "type": "string", "description": "A CSS selector of the form. Default: the form with the cursor in it, else the open dialog, else every form on the page." } }), None),
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_press_key",
            "title": "Press a key",
            "description": "Presses a key on the focused element (or the given one): Enter, Escape, Tab, Backspace, ArrowDown, a letter, or a combination such as Shift+Tab or Meta+a.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "key": { "type": "string" } }), Some(false)),
                "required": ["key"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_scroll",
            "title": "Scroll",
            "description": "Scrolls an element into view, or the page (or its main scrolling area) up, down, to the top or to the bottom.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({
                    "direction": { "type": "string", "enum": ["down", "up", "top", "bottom"] },
                    "pixels": { "type": "integer", "description": "How far for up and down (default: most of a screen)." },
                }), Some(false)),
            },
            "annotations": acts,
        }),
        json!({
            "name": "browser_wait_for",
            "title": "Wait for the page",
            "description": "Waits until text or an element (a CSS selector) is on the page, or with gone, until it is not any more.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({
                    "text": { "type": "string" },
                    "selector": { "type": "string" },
                    "gone": { "type": "boolean" },
                    "timeout_seconds": { "type": "number", "description": "At most this long (default 10, at most 60)." },
                }), None),
            },
            "annotations": read_only,
        }),
        json!({
            "name": "browser_evaluate",
            "title": "Run JavaScript in the page",
            "description": "Runs JavaScript in the page and returns its value as JSON: an expression (`document.title`) or a function body with return; await works. Prefer the other tools for clicking and typing.",
            "inputSchema": {
                "type": "object",
                "properties": with(json!({ "script": { "type": "string" } }), None),
                "required": ["script"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false },
        }),
        json!({
            "name": "terminal_tabs",
            "title": "List terminal tabs",
            "description": "The terminal tabs open in Tandom for this worktree (the user's shells, dev servers started from Run buttons): name, folder, and whether a command is running in it.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        }),
        json!({
            "name": "terminal_read",
            "title": "Read a terminal",
            "description": "The latest output of a terminal tab, such as a dev server's log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": { "type": "string", "description": "The tab's name or number from terminal_tabs. Default: the one shown." },
                    "lines": { "type": "integer", "description": "How many of the last lines (default 100, at most 2000)." },
                },
            },
            "annotations": read_only,
        }),
        json!({
            "name": "terminal_run",
            "title": "Run a command in a terminal tab",
            "description": "Runs a command in a terminal tab of its own in Tandom, which the user sees and can stop, and which keeps running after your turn. For dev servers, watchers and other long-running commands. Waits until a server says its address, the command ends, or wait_seconds passed, then returns the output so far; terminal_read gives more later. Running the same command in the same folder again replaces its tab when it has ended, and is refused while it still runs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "The command, as typed in the user's login shell, e.g. \"npm run dev\"." },
                    "dir": { "type": "string", "description": "The folder to run it in: a path inside the worktree, relative to it (\"frontend\") or absolute. Default: the worktree folder." },
                    "wait_seconds": { "type": "number", "description": "How long to wait for the address or the end (default 15, at most 60)." },
                },
                "required": ["command"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": true },
        }),
        json!({
            "name": "terminal_input",
            "title": "Answer a command in a terminal tab",
            "description": "Types into the command that runs in a terminal tab, when it asks something (\"Overwrite? [y/N]\", a menu to choose from) or is interactive (a REPL). Types text, then presses keys, and returns the output that follows. Read the question with terminal_read first. Only while a command runs there: terminal_run starts one. Not for passwords: the user types those.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": { "type": "string", "description": "The tab's name or number from terminal_tabs." },
                    "text": { "type": "string", "description": "What to type, one line." },
                    "keys": {
                        "type": "array",
                        "items": { "type": "string", "enum": INPUT_KEYS },
                        "description": "Keys to press after the text, in order, e.g. [\"down\", \"space\", \"enter\"]. Default: enter when there is text. Give [] to type without Enter.",
                    },
                    "wait_seconds": { "type": "number", "description": "How long to wait at most for the output to come to rest (default 10, at most 60)." },
                },
                "required": ["tab"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": true },
        }),
        json!({
            "name": "terminal_stop",
            "title": "Stop the command in a terminal tab",
            "description": "Presses Ctrl+C in a terminal tab and waits until the command running there has ended. The tab and its output stay. The user may have started it: stop only what the task needs stopped.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": { "type": "string", "description": "The tab's name or number from terminal_tabs." },
                },
                "required": ["tab"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false },
        }),
        json!({
            "name": "files_list",
            "title": "Look in the file explorer",
            "description": "What the user sees in Tandom's file explorer: the files and folders of this worktree with the folders they have open, what is selected, what is open in the editor, and what is new, modified or ignored by git. Look here first when the user names a file or folder without its path; it is often at the top level. With path: what is in that one folder, also when it is closed in the explorer.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string", "description": "A folder, relative to the worktree folder or absolute. Default: the explorer as the user sees it." } },
            },
            "annotations": read_only,
        }),
        json!({
            "name": "files_reveal",
            "title": "Show in the file explorer",
            "description": "Shows the user a file or folder in Tandom's file explorer: opens the folders above it, selects it and scrolls to it. A folder is opened too. For when they ask where it is. editor_open shows what is in a file.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string", "description": "The file or folder, relative to the worktree folder or absolute." } },
                "required": ["path"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "editor_open",
            "title": "Show a file",
            "description": "Shows the user a file of this worktree in Tandom's editor, at a line. For when they ask where something is or want to see it. It does not give you the text: read files with your own tools.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The file, relative to the worktree folder or absolute." },
                    "line": { "type": "integer", "description": "The line to show, from 1." },
                },
                "required": ["path"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "diff_open",
            "title": "Show a file's changes",
            "description": "Shows the user the uncommitted changes of a file (the last commit next to the file now) in Tandom's editor. For when they ask what changed.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string", "description": "The file, relative to the worktree folder or absolute. It may be deleted." } },
                "required": ["path"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "workspace_list",
            "title": "List workspaces and worktrees",
            "description": "The workspaces (projects) Tandom knows and the worktrees in each: name, folder, which are open, which one the user has on screen, which one you are in, and where an agent is working.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        }),
        json!({
            "name": "workspace_open",
            "title": "Open a workspace",
            "description": "Opens a workspace (project) in Tandom and shows it to the user: one from workspace_list, or any folder on this computer by its path. Only when the user asks for it.",
            "inputSchema": {
                "type": "object",
                "properties": { "workspace": { "type": "string", "description": "Its name from workspace_list, or the absolute path of a folder (~ works)." } },
                "required": ["workspace"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "workspace_close",
            "title": "Close a workspace",
            "description": "Closes a workspace (project) in Tandom, with the tabs, terminals and agents of all its worktrees. Nothing on disk changes, and workspace_open brings it back. Also works for the workspace you are in: it then closes when your turn ends, which stops you. Refused while another agent or a command in a terminal tab runs there, or something is not saved or sent. Only when the user asks for it.",
            "inputSchema": {
                "type": "object",
                "properties": { "workspace": { "type": "string", "description": "Its name or folder from workspace_list." } },
                "required": ["workspace"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "worktree_open",
            "title": "Show a worktree",
            "description": "Puts a worktree on the user's screen, opening it when it is not open yet. You keep working in your own. Only when the user asks for it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worktree": { "type": "string", "description": "Its name (\"LOGIN-42\", \"main\") or folder from workspace_list." },
                    "workspace": { "type": "string", "description": "The workspace it is in. Default: the one you are in." },
                },
                "required": ["worktree"],
            },
            "annotations": acts,
        }),
        json!({
            "name": "worktree_create",
            "title": "Create a worktree",
            "description": "Makes a worktree for a ticket: a folder with a checkout of the workspace's repos on a new branch (or on the branch when it exists), with files such as .env copied from main. The setup commands of the repos then run in its terminal tabs. It opens in the background, unless show is set. Fetches first, so it can take minutes. Only when the user asks for it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "The ticket, e.g. \"LOGIN-42\": letters, digits, '-', '_' and '.'." },
                    "workspace": { "type": "string", "description": "The workspace to make it in. Default: the one you are in." },
                    "branch": { "type": "string", "description": "Default: the workspace's own pattern, e.g. feature/LOGIN-42." },
                    "base": { "type": "string", "description": "The branch to start from, in every repo. Default: each repo's base branch." },
                    "repos": { "type": "array", "items": { "type": "string" }, "description": "Only these repos get a checkout; the others are used from main. Default: all of them." },
                    "prompt": { "type": "string", "description": "Text to put in the agent's input there. It is not sent: the user reads it and sends it." },
                    "show": { "type": "boolean", "description": "Put it on the user's screen when it is made." },
                },
                "required": ["name"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": true },
        }),
        json!({
            "name": "worktree_finish",
            "title": "Finish a worktree",
            "description": "Removes a worktree that is done: its checkouts, its folder, and its branch where that is fully merged. Commits stay on the branch. Refused for main and the worktree you are in, while an agent or command runs there, and when files would be lost (not committed, not saved, or ignored by git and different from main): the user can still do that with Finish in Tandom. Only when the user asks for it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worktree": { "type": "string", "description": "Its name or folder from workspace_list." },
                    "workspace": { "type": "string", "description": "The workspace it is in. Default: the one you are in." },
                    "drop_databases": { "type": "boolean", "description": "Also delete the databases Tandom made for it, with what is in them (default false). Only when the user says so." },
                },
                "required": ["worktree"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false },
        }),
    ]
}

/// The bridge: the MCP server process the CLI starts. Connects to the app and copies messages
/// both ways until either side hangs up. Returns the exit code.
pub fn run_bridge() -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let (Some(socket), Some(token)) = (std::env::var_os(SOCKET_VAR), std::env::var(TOKEN_VAR).ok()) else {
            eprintln!("tandom {BRIDGE_ARG}: started without {SOCKET_VAR} and {TOKEN_VAR}; only Tandom starts this.");
            return 2;
        };
        let dir = std::env::var(DIR_VAR).ok().or_else(|| std::env::current_dir().ok().map(|d| d.display().to_string())).unwrap_or_default();
        let stream = match UnixStream::connect(&socket) {
            Ok(stream) => stream,
            Err(e) => {
                eprintln!("tandom {BRIDGE_ARG}: could not reach Tandom at {}: {e}", Path::new(&socket).display());
                return 1;
            }
        };
        let Ok(mut to_app) = stream.try_clone() else {
            return 1;
        };
        let hello = json!({ "token": token, "dir": dir }).to_string();
        if writeln!(to_app, "{hello}").is_err() {
            return 1;
        }
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else {
                    break;
                };
                if writeln!(to_app, "{line}").and_then(|_| to_app.flush()).is_err() {
                    break;
                }
            }
            // the agent is gone: so is this process
            std::process::exit(0);
        });
        let stdout = std::io::stdout();
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else {
                break;
            };
            let mut out = stdout.lock();
            if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
        0
    }
    #[cfg(not(unix))]
    {
        eprintln!("tandom {BRIDGE_ARG}: needs a Unix socket");
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(message: Value) -> Option<Value> {
        handle_message(&message, Path::new("/w/LOGIN-42"), Access::All, &|call| {
            ToolReply::text(format!("{} in {} with {}", call.name, call.dir.display(), call.args))
        })
    }

    #[test]
    fn initialize_answers_the_version_asked_when_known() {
        let answer = ask(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } })).unwrap();
        assert_eq!(answer["id"], 1);
        assert_eq!(answer["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(answer["result"]["serverInfo"]["name"], "tandom");
        assert!(answer["result"]["capabilities"]["tools"].is_object());
        let answer = ask(json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "1999-01-01" } })).unwrap();
        assert_eq!(answer["result"]["protocolVersion"], *PROTOCOL_VERSIONS.last().unwrap());
    }

    #[test]
    fn notifications_get_no_answer() {
        assert!(ask(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        assert!(ask(json!({ "jsonrpc": "2.0", "id": 5, "result": {} })).is_none());
    }

    #[test]
    fn tools_list_has_every_tool_with_a_schema() {
        let answer = ask(json!({ "jsonrpc": "2.0", "id": "a", "method": "tools/list" })).unwrap();
        let tools = answer["result"]["tools"].as_array().unwrap();
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
        }
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for allowed in AUTO_ALLOWED {
            assert!(names.contains(allowed), "{allowed}");
        }
        assert!(names.contains(&"browser_evaluate"));
        assert!(!AUTO_ALLOWED.contains(&"browser_evaluate"));
        for command in COMMAND_TOOLS.iter().chain(WORKSPACE_TOOLS) {
            assert!(names.contains(command) && !AUTO_ALLOWED.contains(command), "{command}");
        }
    }

    /// An agent that can not ask neither sees the command and workspace tools nor can call them.
    #[test]
    fn a_limited_agent_has_no_command_tools() {
        let ask = |message: Value| handle_message(&message, Path::new("/w"), Access::NoCommands, &|_| ToolReply::text("ran")).unwrap();
        let answer = ask(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
        let names: Vec<&str> = answer["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"terminal_read"));
        assert!(names.contains(&"workspace_list"));
        for command in COMMAND_TOOLS.iter().chain(WORKSPACE_TOOLS) {
            assert!(!names.contains(command), "{command}");
            let answer = ask(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": command, "arguments": {} } }));
            assert_eq!(answer["error"]["code"], -32602);
        }
        let answer = ask(json!({ "jsonrpc": "2.0", "id": 3, "method": "initialize", "params": {} }));
        assert!(!answer["result"]["instructions"].as_str().unwrap().contains("terminal_run"));
        assert!(!answer["result"]["instructions"].as_str().unwrap().contains("worktree_create"));
    }

    /// A session that plans sees the tools that only look, and can call no other.
    #[test]
    fn a_planning_agent_only_looks() {
        let ask = |message: Value| handle_message(&message, Path::new("/w"), Access::Look, &|_| ToolReply::text("ran")).unwrap();
        let answer = ask(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }));
        let names: Vec<&str> = answer["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(names.len(), READ_ONLY.len());
        for tool in tool_definitions() {
            let name = tool["name"].as_str().unwrap();
            let reads = tool["annotations"]["readOnlyHint"] == true;
            assert_eq!((READ_ONLY.contains(&name), names.contains(&name)), (reads, reads), "{name}");
            let answer = ask(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": name } }));
            assert_eq!(answer.get("error").is_none(), reads, "{name}");
            assert!(!reads || AUTO_ALLOWED.contains(&name), "{name}");
            assert!(reads || !LOOK_INSTRUCTIONS.contains(name), "{name}");
        }
    }

    #[test]
    fn every_agent_is_told_not_to_search_the_whole_home_folder() {
        for access in [Access::All, Access::NoCommands, Access::Look] {
            let hello = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
            let answer = handle_message(&hello, Path::new("/w"), access, &|_| ToolReply::text("ran")).unwrap();
            assert!(answer["result"]["instructions"].as_str().unwrap().contains(SEARCH_INSTRUCTIONS));
        }
    }

    #[test]
    fn without_videos_an_agent_hears_nothing_of_recording() {
        for access in [Access::All, Access::NoCommands, Access::Look] {
            let has = |records| tools_for(access, records).iter().any(|tool| tool["name"] == "browser_record");
            assert_eq!((has(true), has(false)), (access != Access::Look, false));
            assert_eq!(instructions(access, true).contains("browser_record"), access != Access::Look);
            assert!(!instructions(access, false).contains("browser_record"));
        }
    }

    /// The switch of a running session counts for its next call.
    #[test]
    fn a_switched_token_follows_the_mode() {
        let look_only = Arc::new(AtomicBool::new(true));
        SWITCHES.lock().unwrap().push(("switch-1".into(), Arc::downgrade(&look_only)));
        let hello = r#"{"token":"switch-1","dir":"/w"}"#;
        let (_, grant) = check_hello(hello, &tokens()).unwrap();
        let call = |name: &str| grant.run(ToolCall { dir: "/w".into(), name: name.into(), args: json!({}) }, |_| ToolReply::text("ran")).is_error;
        assert!(call("browser_click") && call("terminal_run") && call("files_reveal"));
        assert!(!call("files_list"));
        look_only.store(false, Ordering::SeqCst);
        assert!(!call("browser_click") && !call("terminal_run"));
        drop((grant, look_only));
        assert!(check_hello(hello, &tokens()).is_none(), "the session is gone");
    }

    fn tokens() -> Tokens {
        Tokens { all: "abc".into(), without_commands: "xyz".into(), look: "eye".into() }
    }

    #[test]
    fn limiting_a_server_swaps_only_our_token() {
        let mut server = McpServerConfig { name: SERVER_NAME.into(), ..Default::default() };
        server.env.insert(TOKEN_VAR.into(), "abc".into());
        swap_token(&mut server, &tokens(), "xyz");
        assert_eq!(server.env[TOKEN_VAR], "xyz");
        server.env.insert(TOKEN_VAR.into(), "theirs".into());
        swap_token(&mut server, &tokens(), "xyz");
        assert_eq!(server.env[TOKEN_VAR], "theirs");
    }

    #[test]
    fn tool_calls_reach_the_app_with_the_folder() {
        let answer = ask(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "browser_snapshot", "arguments": { "tab": 2 } } })).unwrap();
        assert_eq!(answer["result"]["isError"], false);
        assert_eq!(answer["result"]["content"][0]["text"], "browser_snapshot in /w/LOGIN-42 with {\"tab\":2}");
        let answer = ask(json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": { "name": "rm_rf" } })).unwrap();
        assert_eq!(answer["error"]["code"], -32602);
    }

    #[test]
    fn a_chat_has_the_tools_in_its_own_form() {
        let chats = crate::model::chats_dir();
        let ask = |method: &str, dir: &Path| handle_message(&json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": {} }), dir, Access::All, &|_| ToolReply::text("ran")).unwrap();
        let names_worktree = |dir: &Path| {
            let answer = ask("tools/list", dir);
            let tools = answer["result"]["tools"].as_array().unwrap();
            let open = tools.iter().find(|tool| tool["name"] == "browser_open").unwrap();
            open["inputSchema"]["required"].as_array().unwrap().contains(&json!("worktree"))
        };
        assert!(names_worktree(&chats) && !names_worktree(Path::new("/w")));
        let told = |dir: &Path| ask("initialize", dir)["result"]["instructions"].as_str().unwrap().to_string();
        assert!(told(&chats).contains("Leave the projects alone") && told(&chats).contains(SEARCH_INSTRUCTIONS));
        assert_eq!(told(Path::new("/w")), instructions(Access::All, records()));
    }

    #[test]
    fn images_are_base64() {
        let reply = ToolReply { content: vec![Content::Image { media_type: "image/png".into(), data: vec![1, 2, 3] }], is_error: false };
        assert_eq!(reply_json(&reply)["content"][0], json!({ "type": "image", "mimeType": "image/png", "data": "AQID" }));
    }

    #[test]
    fn unknown_methods_are_errors() {
        assert_eq!(ask(json!({ "jsonrpc": "2.0", "id": 9, "method": "sampling/whatever" })).unwrap()["error"]["code"], -32601);
    }

    #[test]
    fn hello_needs_the_token() {
        let check = |line: &str| check_hello(line, &tokens()).map(|(dir, grant)| (dir, grant.access));
        assert_eq!(check(r#"{"token":"abc","dir":"/w/x"}"#), Some((PathBuf::from("/w/x"), Access::All)));
        assert_eq!(check(r#"{"token":"xyz","dir":"/w/x"}"#), Some((PathBuf::from("/w/x"), Access::NoCommands)));
        assert_eq!(check(r#"{"token":"eye","dir":"/w/x"}"#), Some((PathBuf::from("/w/x"), Access::Look)));
        assert_eq!(check(r#"{"token":"abd","dir":"/w/x"}"#), None);
        assert_eq!(check(r#"{"token":"ab","dir":"/w/x"}"#), None);
        assert_eq!(check(r#"{"dir":"/w/x"}"#), None);
        assert_eq!(check("nonsense"), None);
    }

    #[test]
    fn allowed_tools_are_named_for_claude() {
        assert!(allowed_tools_arg(AUTO_ALLOWED).starts_with("mcp__tandom__browser_tabs,mcp__tandom__browser_open,"));
        let denied = disallowed_tools_arg();
        for rule in ["Read(~/Library/WebKit/io.github.tygovanommen.tandom/**)", "Read(~/Library/HTTPStorages/io.github.tygovanommen.tandom.binarycookies)"] {
            assert!(denied.split(',').any(|denied| denied == rule), "{rule}");
        }
    }

    /// The whole path: a bridge process's lines over a real socket to a fake app.
    #[cfg(unix)]
    #[test]
    fn a_connection_answers_over_the_socket() {
        use std::os::unix::net::UnixStream;
        let (app, mut bridge) = UnixStream::pair().unwrap();
        let on_call: OnCall = Arc::new(|call: ToolCall, replier: Replier| replier.send(ToolReply::text(format!("did {}", call.name))));
        let server = std::thread::spawn(move || connection(app, &tokens(), on_call));
        writeln!(bridge, r#"{{"token":"abc","dir":"/w/a"}}"#).unwrap();
        writeln!(bridge, r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"terminal_tabs"}}}}"#).unwrap();
        let mut lines = BufReader::new(bridge.try_clone().unwrap()).lines();
        let answer: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(answer["result"]["content"][0]["text"], "did terminal_tabs");
        drop(lines);
        bridge.shutdown(std::net::Shutdown::Both).unwrap();
        server.join().unwrap();
    }
}
