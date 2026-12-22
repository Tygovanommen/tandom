//! Tandom's own MCP server: lets the agent use the app's browser tabs and read its terminals.
//!
//! An agent can already open a page in the in-app browser ([`crate::browser_shim`]), but not
//! see or use it. With these tools it can open a page, read it, click, type, take a screenshot,
//! read the console and failed requests, and read what a dev server prints in a terminal tab:
//! check a frontend change itself instead of asking the user to look.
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
//! Claude asks before an MCP tool runs unless a rule allows it. [`AUTO_ALLOWED`] (reading the
//! page, clicking, typing, the terminals) is passed as `--allowedTools`: asking for every click
//! would make the tools useless. `browser_evaluate` (any script in the page) is left to the
//! session's permission mode.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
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

/// Tools that run without asking: they read, or do what a user does with the mouse and keys.
pub const AUTO_ALLOWED: &[&str] = &[
    "browser_tabs",
    "browser_open",
    "browser_navigate",
    "browser_snapshot",
    "browser_screenshot",
    "browser_console",
    "browser_click",
    "browser_type",
    "browser_select",
    "browser_press_key",
    "browser_scroll",
    "browser_wait_for",
    "terminal_tabs",
    "terminal_read",
];

/// What the server tells the agent about itself (MCP `instructions`).
const INSTRUCTIONS: &str = "Tandom is the app the user runs you in. These tools use its in-app browser tabs and terminal tabs \
of the worktree you work in, which the user sees too. Use them to check a frontend change yourself instead of asking \
the user to look: open the page (browser_open), read it (browser_snapshot gives the text and [eN] refs of the \
elements to click or type into), act on it, and look at browser_console for errors and failed requests. A \
screenshot (browser_screenshot) shows how it looks. A dev server the user started runs in a terminal tab: \
terminal_read shows what it printed.";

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

/// The socket the app listens on and the token a bridge must show.
struct Serving {
    socket: PathBuf,
    token: String,
}

static SERVING: OnceLock<Serving> = OnceLock::new();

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
        let token = random_token().ok_or("No randomness for the tool socket's token")?;
        let on_call: OnCall = Arc::new(on_call);
        let expected = token.clone();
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
        let _ = SERVING.set(Serving { socket, token });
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
/// when the app does not serve (yet), or its own program can not be found.
pub fn server_config(dir: &Path) -> Option<McpServerConfig> {
    let serving = SERVING.get()?;
    let program = std::env::current_exe().ok()?;
    let mut env = std::collections::BTreeMap::new();
    env.insert(SOCKET_VAR.to_string(), serving.socket.display().to_string());
    env.insert(TOKEN_VAR.to_string(), serving.token.clone());
    env.insert(DIR_VAR.to_string(), dir.display().to_string());
    Some(McpServerConfig {
        name: SERVER_NAME.to_string(),
        command: program.display().to_string(),
        args: vec![BRIDGE_ARG.to_string()],
        env,
        enabled: true,
    })
}

/// The `--allowedTools` value for [`AUTO_ALLOWED`]: `mcp__tandom__browser_tabs,...`.
pub fn allowed_tools_arg() -> String {
    AUTO_ALLOWED.iter().map(|tool| format!("mcp__{SERVER_NAME}__{tool}")).collect::<Vec<_>>().join(",")
}

pub(crate) fn random_token() -> Option<String> {
    let mut bytes = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// One bridge: checks its hello line, then answers its messages until it hangs up.
#[cfg(unix)]
fn connection(stream: std::os::unix::net::UnixStream, token: &str, on_call: OnCall) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(stream));
    let mut lines = BufReader::new(read_half).lines();
    let Some(Ok(hello)) = lines.next() else {
        return;
    };
    let Some(dir) = check_hello(&hello, token) else {
        return;
    };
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
            let (writer, dir, on_call) = (writer.clone(), dir.clone(), on_call.clone());
            let _ = std::thread::Builder::new().name("app-tools-call".into()).spawn(move || {
                if let Some(answer) = handle_message(&message, &dir, &|call| ask_app(&on_call, call)) {
                    write_message(&writer, &answer);
                }
            });
        } else if let Some(answer) = handle_message(&message, &dir, &|_| ToolReply::error("unreachable")) {
            write_message(&writer, &answer);
        }
    }
}

/// The folder of a bridge's hello line `{"token": ..., "dir": ...}`, when its token is right.
fn check_hello(line: &str, token: &str) -> Option<PathBuf> {
    let hello: Value = serde_json::from_str(line).ok()?;
    let given = hello.get("token")?.as_str()?;
    // the same time whatever the token: compare every byte
    let same = given.len() == token.len() && given.bytes().zip(token.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
    if !same {
        return None;
    }
    Some(PathBuf::from(hello.get("dir")?.as_str()?))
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
/// tool call.
pub fn handle_message(message: &Value, dir: &Path, call: &dyn Fn(ToolCall) -> ToolReply) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str).unwrap_or_default();
    // notifications (`notifications/initialized`, `notifications/cancelled`) and answers to
    // requests we never make
    let id = id.filter(|_| !method.is_empty())?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
            let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).unwrap_or(&PROTOCOL_VERSIONS[PROTOCOL_VERSIONS.len() - 1]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER_NAME, "title": "Tandom", "version": crate::update::CURRENT },
                "instructions": INSTRUCTIONS,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_definitions() }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            if !tool_definitions().iter().any(|tool| tool["name"] == name.as_str()) {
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
        handle_message(&message, Path::new("/w/LOGIN-42"), &|call| {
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
        assert_eq!(check_hello(r#"{"token":"abc","dir":"/w/x"}"#, "abc"), Some(PathBuf::from("/w/x")));
        assert_eq!(check_hello(r#"{"token":"abd","dir":"/w/x"}"#, "abc"), None);
        assert_eq!(check_hello(r#"{"token":"ab","dir":"/w/x"}"#, "abc"), None);
        assert_eq!(check_hello(r#"{"dir":"/w/x"}"#, "abc"), None);
        assert_eq!(check_hello("nonsense", "abc"), None);
    }

    #[test]
    fn allowed_tools_are_named_for_claude() {
        assert!(allowed_tools_arg().starts_with("mcp__tandom__browser_tabs,mcp__tandom__browser_open,"));
    }

    /// The whole path: a bridge process's lines over a real socket to a fake app.
    #[cfg(unix)]
    #[test]
    fn a_connection_answers_over_the_socket() {
        use std::os::unix::net::UnixStream;
        let (app, mut bridge) = UnixStream::pair().unwrap();
        let on_call: OnCall = Arc::new(|call: ToolCall, replier: Replier| replier.send(ToolReply::text(format!("did {}", call.name))));
        let server = std::thread::spawn(move || connection(app, "t0k", on_call));
        writeln!(bridge, r#"{{"token":"t0k","dir":"/w/a"}}"#).unwrap();
        writeln!(bridge, r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"terminal_tabs"}}}}"#).unwrap();
        let mut lines = BufReader::new(bridge.try_clone().unwrap()).lines();
        let answer: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(answer["result"]["content"][0]["text"], "did terminal_tabs");
        drop(lines);
        bridge.shutdown(std::net::Shutdown::Both).unwrap();
        server.join().unwrap();
    }
}
