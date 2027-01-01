//! The app's side of Tandom's MCP tools (`tandom_core::app_tools`): runs each call of an agent
//! against the browser tabs and terminal tabs of the worktree it works in.
//!
//! [`start`] listens; every call becomes a task on the UI thread. A browser tool runs a script
//! of ours in the page (`browser_agent.js`, through `BrowserPanel::call_js`), waits for what it
//! started (a page load), and says where the page is now.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::*;
use serde_json::Value;
use tandom_core::app_tools::{self, Replier, ToolCall, ToolReply};

use crate::editor_pane::EditorPane;
use crate::shell::Shell;
use crate::terminal_panel::TerminalPanel;

/// Starts Tandom's tool server; the task hands its calls to the worktrees' tabs. `None` when it
/// could not listen (the agents then run without these tools).
pub fn start(window: &mut Window, cx: &mut Context<Shell>) -> Option<Task<()>> {
    let (sender, receiver) = async_channel::unbounded::<(ToolCall, Replier)>();
    if let Err(error) = app_tools::serve(move |call, replier| {
        let _ = sender.send_blocking((call, replier));
    }) {
        tandom_core::log::warn(&format!("Tandom's tools for agents are off: {error}"));
        return None;
    }
    Some(cx.spawn_in(window, async move |shell, cx| {
        while let Ok((call, replier)) = receiver.recv().await {
            let shell = shell.clone();
            cx.spawn(async move |cx| {
                let reply = run(shell, call, cx).await;
                replier.send(reply);
            })
            .detach();
        }
    }))
}

async fn run(shell: WeakEntity<Shell>, call: ToolCall, cx: &mut AsyncWindowContext) -> ToolReply {
    let call = match crate::shell::workspace_tools::placed(&shell, call, cx) {
        Ok(call) => call,
        Err(error) => return ToolReply::error(error),
    };
    let Some((editor, terminal)) = shell.update(cx, |shell, _| shell.tool_views(&call.dir)).ok().flatten() else {
        return ToolReply::error(format!("The worktree {} is not open in Tandom.", call.dir.display()));
    };
    let args = &call.args;
    match call.name.as_str() {
        "terminal_tabs" => terminal_tabs(&terminal, cx),
        "terminal_read" => terminal_read(&terminal, args, cx),
        "terminal_run" => match terminal_run(&shell, &terminal, args, &call.dir, cx).await {
            Ok(reply) => reply,
            Err(error) => ToolReply::error(error),
        },
        "terminal_input" => terminal_input(&terminal, args, cx).await.unwrap_or_else(ToolReply::error),
        "terminal_stop" => match terminal_stop(&terminal, args, cx).await {
            Ok(reply) => reply,
            Err(error) => ToolReply::error(error),
        },
        "files_list" => files_list(&shell, args, &call.dir, cx).await.unwrap_or_else(ToolReply::error),
        "files_reveal" => files_reveal(&shell, args, &call.dir, cx).await.unwrap_or_else(ToolReply::error),
        "editor_open" => editor_open(&shell, args, &call.dir, cx).unwrap_or_else(ToolReply::error),
        "diff_open" => diff_open(&shell, args, &call.dir, cx).await.unwrap_or_else(ToolReply::error),
        name if name.starts_with("workspace_") || name.starts_with("worktree_") => {
            crate::shell::workspace_tools::run(&shell, name, args, &call.dir, cx).await.unwrap_or_else(ToolReply::error)
        }
        #[cfg(target_os = "macos")]
        name if name.starts_with("browser_") => browser::run(&editor, name, args, &call.dir, cx).await,
        name => {
            let _ = editor;
            ToolReply::error(format!("{name} is not available here: the in-app browser is macOS only."))
        }
    }
}

fn terminal_tabs(terminal: &Entity<TerminalPanel>, cx: &mut AsyncWindowContext) -> ToolReply {
    let tabs = terminal.read_with(cx, |terminal, cx| terminal.agent_tabs(cx));
    if tabs.is_empty() {
        return ToolReply::text("No terminal tab is open in this worktree.");
    }
    let lines: Vec<String> = tabs
        .iter()
        .enumerate()
        .map(|(ix, (label, dir, busy, shown))| {
            let state = if *busy { "a command is running" } else { "at the prompt" };
            format!("{}. \"{label}\" in {}: {state}{}", ix + 1, dir.display(), if *shown { " (shown)" } else { "" })
        })
        .collect();
    ToolReply::text(lines.join("\n"))
}

/// Lines `terminal_read` gives when not asked, and at most.
const TERMINAL_LINES: usize = 100;
const TERMINAL_MAX_LINES: usize = 2000;

fn terminal_read(terminal: &Entity<TerminalPanel>, args: &Value, cx: &mut AsyncWindowContext) -> ToolReply {
    let which = tab_arg(args);
    let lines = args.get("lines").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(TERMINAL_LINES).clamp(1, TERMINAL_MAX_LINES);
    match terminal.read_with(cx, |terminal, cx| terminal.agent_read(which.as_deref(), lines, cx)) {
        Ok((label, text)) if text.trim().is_empty() => ToolReply::text(format!("The terminal tab \"{label}\" shows nothing yet.")),
        Ok((label, text)) => ToolReply::text(format!("The last {lines} lines of the terminal tab \"{label}\" (at most):\n\n{text}")),
        Err(error) => ToolReply::error(error),
    }
}

/// Which terminal tab a call names, by name or number.
fn tab_arg(args: &Value) -> Option<String> {
    match args.get("tab") {
        Some(Value::String(name)) => Some(name.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// How long `terminal_run` waits when not asked, and at most (well under `CALL_TIMEOUT`).
const RUN_WAIT: f64 = 15.;
const RUN_MAX_WAIT: f64 = 60.;
/// How often a started or stopped command is looked at.
const RUN_POLL: Duration = Duration::from_millis(150);
/// A command that is not seen running this long after it was typed has ended already.
const RUN_STARTS: Duration = Duration::from_millis(700);
/// Lines of output `terminal_run` and `terminal_stop` give back.
const RUN_LINES: usize = 60;
/// Ctrl+C is given this long to end a command; pressed again halfway.
const STOP_WAIT: Duration = Duration::from_secs(8);

async fn terminal_run(
    shell: &WeakEntity<Shell>,
    terminal: &Entity<TerminalPanel>,
    args: &Value,
    worktree: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<ToolReply, String> {
    let command = args.get("command").and_then(Value::as_str).map(str::trim).filter(|c| !c.is_empty()).ok_or("Say what to run (command).")?.to_string();
    let dir = run_dir(worktree, args.get("dir").and_then(Value::as_str))?;
    let wait = args.get("wait_seconds").and_then(Value::as_f64).unwrap_or(RUN_WAIT).clamp(0., RUN_MAX_WAIT);
    let started = terminal.update_in(cx, |terminal, window, cx| terminal.agent_run(&dir, &command, window, cx)).map_err(|e| e.to_string())?;
    let (label, view, again) = started?;
    if !again {
        shell.update(cx, |shell, cx| shell.reveal_terminal(worktree, cx)).ok();
    }

    let begun = Instant::now();
    let mut typed: Option<Instant> = None;
    let mut seen_running = false;
    let mut idle = 0;
    let (mut url, mut ended) = (None, false);
    while begun.elapsed().as_secs_f64() < wait {
        cx.background_executor().timer(RUN_POLL).await;
        let (pending, busy, text) = view.read_with(cx, |view, _| (view.run_pending(), view.busy(), view.recent_text(RUN_LINES).unwrap_or_default()));
        if pending {
            continue;
        }
        let typed = *typed.get_or_insert_with(Instant::now);
        seen_running |= busy;
        // between two commands (`a && b`) the shell is in front for a moment: look twice
        idle = if busy { 0 } else { idle + 1 };
        if idle >= 2 && (seen_running || typed.elapsed() >= RUN_STARTS) {
            ended = true;
            break;
        }
        url = tandom_core::dev_server::announced_url(&text);
        if busy && url.is_some() {
            break;
        }
    }
    let output = view.read_with(cx, |view, _| view.recent_text(RUN_LINES).unwrap_or_default());
    let state = match (ended, url) {
        (true, _) => "It has ended.".to_string(),
        (false, Some(url)) => format!("It is running; the server says it is at {url}"),
        (false, None) => "It is still running.".to_string(),
    };
    Ok(ToolReply::text(format!("Ran `{command}` in the terminal tab \"{label}\" ({}). {state}\n\nOutput so far:\n\n{output}", dir.display())))
}

/// How long `terminal_input` waits at most when not asked.
const INPUT_WAIT: f64 = 10.;
/// Between the text and each key: a menu reads keys that come in one piece as one.
const KEY_PAUSE: Duration = Duration::from_millis(60);
/// The output has come to rest when nothing was printed for this long.
const INPUT_QUIET: Duration = Duration::from_millis(900);

/// What `terminal_input` types: its text and the keys after it.
fn input_of(args: &Value) -> Result<(String, Vec<String>), String> {
    let text = args.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
    if text.contains(['\n', '\r']) {
        return Err("text is one line; send the lines one by one.".into());
    }
    let keys = match args.get("keys").and_then(Value::as_array) {
        Some(keys) => keys.iter().map(|key| key.as_str().unwrap_or_default().to_ascii_lowercase()).collect(),
        None if text.is_empty() => Vec::new(),
        None => vec!["enter".to_string()],
    };
    if let Some(key) = keys.iter().find(|key| !app_tools::INPUT_KEYS.contains(&key.as_str())) {
        return Err(format!("There is no key \"{key}\". The keys: {}.", app_tools::INPUT_KEYS.join(", ")));
    }
    if text.is_empty() && keys.is_empty() {
        return Err("Say what to type (text) or which keys to press (keys).".into());
    }
    Ok((text, keys))
}

async fn terminal_input(terminal: &Entity<TerminalPanel>, args: &Value, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
    // no default: it must be clear which command gets it
    let which = tab_arg(args).filter(|tab| !tab.trim().is_empty()).ok_or("Say which tab (its name or number from terminal_tabs).")?;
    let (text, keys) = input_of(args)?;
    let wait = args.get("wait_seconds").and_then(Value::as_f64).unwrap_or(INPUT_WAIT).clamp(0., RUN_MAX_WAIT);
    let (label, view) = terminal.read_with(cx, |terminal, _| terminal.agent_find(Some(&which)))?;
    // Looked at again before every key: at the shell's prompt it would be a command of the user's.
    let takes = |cx: &mut AsyncWindowContext| {
        view.read_with(cx, |view, _| {
            if view.run_pending() || !view.busy() {
                Err(format!("No command is running in the terminal tab \"{label}\", so there is nothing to answer. terminal_run runs one."))
            } else if view.asks_password() {
                Err(format!("The command in the terminal tab \"{label}\" asks for a password. The user types that; ask them to."))
            } else {
                Ok(())
            }
        })
    };
    takes(cx)?;
    let mut typed = 0;
    if !text.is_empty() {
        view.read_with(cx, |view, _| view.type_text(&text));
        typed += 1;
    }
    for key in &keys {
        if typed > 0 {
            cx.background_executor().timer(KEY_PAUSE).await;
            if let Err(error) = takes(cx) {
                let output = view.read_with(cx, |view, _| view.recent_text(RUN_LINES).unwrap_or_default());
                return Err(format!("Stopped before pressing {key}: {error}\n\nThe last output:\n\n{output}"));
            }
        }
        view.read_with(cx, |view, _| view.press_key(key));
        typed += 1;
    }

    let begun = Instant::now();
    let read = |cx: &mut AsyncWindowContext| view.read_with(cx, |view, _| (view.busy(), view.recent_text(RUN_LINES).unwrap_or_default()));
    let (mut last, mut changed, mut idle) = (String::new(), Instant::now(), 0);
    while begun.elapsed().as_secs_f64() < wait {
        cx.background_executor().timer(RUN_POLL).await;
        let (busy, text) = read(cx);
        idle = if busy { 0 } else { idle + 1 };
        if text != last {
            (last, changed) = (text, Instant::now());
        }
        if idle >= 2 || changed.elapsed() >= INPUT_QUIET {
            break;
        }
    }
    let (busy, output) = read(cx);
    let state = if busy { "The command is still running." } else { "The command has ended." };
    Ok(ToolReply::text(format!("Typed it in the terminal tab \"{label}\". {state}\n\nThe last output:\n\n{output}")))
}

async fn terminal_stop(terminal: &Entity<TerminalPanel>, args: &Value, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
    // no default: it must be clear which command is stopped
    let which = tab_arg(args).filter(|tab| !tab.trim().is_empty()).ok_or("Say which tab (its name or number from terminal_tabs).")?;
    let (label, view) = terminal.read_with(cx, |terminal, _| terminal.agent_find(Some(&which)))?;
    if !view.read_with(cx, |view, _| view.busy()) {
        return Ok(ToolReply::text(format!("No command is running in the terminal tab \"{label}\".")));
    }
    view.update(cx, |view, cx| view.interrupt(cx));
    let begun = Instant::now();
    let (mut again, mut idle) = (false, 0);
    while idle < 2 {
        cx.background_executor().timer(RUN_POLL).await;
        idle = if view.read_with(cx, |view, _| view.busy()) { 0 } else { idle + 1 };
        if idle == 0 && begun.elapsed() >= STOP_WAIT {
            return Err(format!("The command in the terminal tab \"{label}\" still runs after two times Ctrl+C. The user can stop it there."));
        }
        // some programs ask, or finish something first, at the first one
        if idle == 0 && !again && begun.elapsed() >= STOP_WAIT / 2 {
            again = true;
            view.update(cx, |view, cx| view.interrupt(cx));
        }
    }
    let output = view.read_with(cx, |view, _| view.recent_text(20).unwrap_or_default());
    Ok(ToolReply::text(format!("Stopped the command in the terminal tab \"{label}\". Its last output:\n\n{output}")))
}

/// The file a call names (`path`), as the app writes it: taken from the worktree and inside it,
/// also when a link leads there. It need not exist.
fn file_arg(worktree: &Path, args: &Value) -> Result<PathBuf, String> {
    use std::path::Component;
    let given = args.get("path").and_then(Value::as_str).map(str::trim).filter(|path| !path.is_empty()).ok_or("Say which file (path).")?;
    let outside = || format!("{given} is outside the worktree {}.", worktree.display());
    let path = worktree.join(given);
    // an agent may know the worktree by its real path (`/private/tmp` for `/tmp`)
    let real_root = worktree.canonicalize().map_err(|e| format!("{}: {e}", worktree.display()))?;
    let rest = path.strip_prefix(worktree).or_else(|_| path.strip_prefix(&real_root)).map_err(|_| outside())?;
    let mut inside = PathBuf::new();
    for part in rest.components() {
        match part {
            Component::Normal(name) => inside.push(name),
            Component::CurDir => {}
            Component::ParentDir if inside.pop() => {}
            _ => return Err(outside()),
        }
    }
    let path = worktree.join(inside);
    match path.canonicalize() {
        Ok(real) if !real.starts_with(&real_root) => Err(outside()),
        _ => Ok(path),
    }
}

/// Rows `files_list` gives at most.
const FILES_MAX: usize = 500;
/// How long the file explorer may take to read its folders, and how often it is looked at.
const FILES_WAIT: Duration = Duration::from_secs(5);
const FILES_POLL: Duration = Duration::from_millis(50);

async fn files_list(shell: &WeakEntity<Shell>, args: &Value, worktree: &Path, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
    let files = shell
        .read_with(cx, |shell, _| shell.files_for_agent(worktree))
        .map_err(|_| "Tandom's window is closed.")?
        .ok_or("This worktree is not open in Tandom.")?;
    if args.get("path").and_then(Value::as_str).is_some_and(|path| !path.trim().is_empty()) {
        let dir = file_arg(worktree, args)?;
        if !dir.is_dir() {
            return Err(format!("There is no folder {}.", dir.display()));
        }
        let read = dir.clone();
        let nodes = cx.background_executor().spawn(async move { crate::file_tree::load_dir(&read) }).await;
        if nodes.is_empty() {
            return Ok(ToolReply::text(format!("{} is empty.", dir.display())));
        }
        let text = files.read_with(cx, |files, _| files.describe_nodes(nodes, worktree, FILES_MAX));
        return Ok(ToolReply::text(format!("In {} (paths from {}):\n\n{text}", dir.display(), worktree.display())));
    }
    // read now: a file that was just made may not have its row yet
    files.update(cx, |files, cx| files.refresh(cx));
    let begun = Instant::now();
    while files.read_with(cx, |files, _| files.is_loading()) && begun.elapsed() < FILES_WAIT {
        cx.background_executor().timer(FILES_POLL).await;
    }
    let text = files.read_with(cx, |files, _| files.describe(worktree, FILES_MAX));
    Ok(ToolReply::text(format!("The file explorer (paths from {}):\n\n{text}", worktree.display())))
}

async fn files_reveal(shell: &WeakEntity<Shell>, args: &Value, worktree: &Path, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
    let path = file_arg(worktree, args)?;
    if !path.exists() {
        return Err(format!("There is no file or folder {}.", path.display()));
    }
    let is_dir = path.is_dir();
    let (files, note) = shell
        .update(cx, |shell, cx| Some((shell.files_for_agent(worktree)?, shell.reveal_for_agent(worktree, &path, is_dir, cx)?)))
        .map_err(|_| "Tandom's window is closed.")?
        .ok_or("This worktree is not open in Tandom.")?;
    let begun = Instant::now();
    while !files.read_with(cx, |files, _| files.revealed()) {
        if begun.elapsed() >= FILES_WAIT {
            files.update(cx, |files, _| files.stop_revealing());
            return Err(format!("The file explorer does not show {}.", path.display()));
        }
        cx.background_executor().timer(FILES_POLL).await;
    }
    Ok(ToolReply::text(format!("Selected {} in the file explorer.{note}", path.display())))
}

fn editor_open(shell: &WeakEntity<Shell>, args: &Value, worktree: &Path, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
    let path = file_arg(worktree, args)?;
    if !path.is_file() {
        return Err(format!("There is no file {}.", path.display()));
    }
    let line = args.get("line").and_then(Value::as_u64).map(|line| line.max(1) as usize);
    let note = shell
        .update_in(cx, |shell, window, cx| shell.show_file_for_agent(worktree, &path, line, window, cx))
        .map_err(|_| "Tandom's window is closed.")?
        .ok_or("This worktree is not open in Tandom.")?;
    let at = line.map(|line| format!(" at line {line}")).unwrap_or_default();
    Ok(ToolReply::text(format!("Opened {}{at} in the editor.{note}", path.display())))
}

async fn diff_open(shell: &WeakEntity<Shell>, args: &Value, worktree: &Path, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
    let path = file_arg(worktree, args)?;
    let (repo, rest) = shell
        .read_with(cx, |shell, _| shell.repo_of(worktree, &path))
        .map_err(|_| "Tandom's window is closed.")?
        .ok_or_else(|| format!("{} is not in one of this worktree's repos.", path.display()))?;
    // read now: the app's own status can be some seconds old, from before the agent's last edit
    let dir = repo.dir.clone();
    let status = cx.background_executor().spawn(async move { tandom_core::api::repo_status(&dir) }).await;
    let file = status.files.iter().find(|file| file.path == rest || file.path.ends_with('/') && rest.starts_with(&file.path));
    match file {
        None => return Err(format!("{} has no uncommitted changes. editor_open shows the file.", path.display())),
        Some(file) if file.kind == "U" => return Err(format!("{} has a merge conflict; the user can open it from the Commit view.", path.display())),
        Some(_) => {}
    }
    let shown = shell
        .update_in(cx, |shell, window, cx| shell.show_change_for_agent(worktree, repo, rest, window, cx))
        .map_err(|_| "Tandom's window is closed.")?;
    if !shown {
        return Err("The user has another worktree on screen now, so the changes can not be shown.".into());
    }
    Ok(ToolReply::text(format!("The user sees the changes of {} in the editor.", path.display())))
}

/// The folder `terminal_run` runs in: `dir` taken from the worktree, and inside it.
fn run_dir(worktree: &Path, dir: Option<&str>) -> Result<PathBuf, String> {
    let Some(dir) = dir.map(str::trim).filter(|dir| !dir.is_empty()) else {
        return Ok(worktree.to_path_buf());
    };
    let path = worktree.join(dir);
    let (Ok(real), Ok(root)) = (path.canonicalize(), worktree.canonicalize()) else {
        return Err(format!("There is no folder {}.", path.display()));
    };
    if !real.is_dir() {
        return Err(format!("{} is not a folder.", path.display()));
    }
    let rest = real.strip_prefix(&root).map_err(|_| format!("{} is outside the worktree {}.", path.display(), worktree.display()))?;
    // as the app writes it, so that it is the same folder as a repo's or an earlier run's
    Ok(if rest.as_os_str().is_empty() { worktree.to_path_buf() } else { worktree.join(rest) })
}

/// The folder an agent runs in, as the shell knows its worktrees: the worktree folder itself
/// or one inside it.
pub fn owns(worktree: &Path, dir: &Path) -> bool {
    dir.starts_with(worktree)
}

/// For [`Shell`]: the editor and terminal of the worktree `dir` is in, the deepest one.
pub fn pick_view<'a, T>(views: impl Iterator<Item = (&'a PathBuf, &'a T)>, dir: &Path) -> Option<&'a T> {
    views.filter(|(worktree, _)| owns(worktree, dir)).max_by_key(|(worktree, _)| worktree.components().count()).map(|(_, view)| view)
}

#[cfg(target_os = "macos")]
mod browser {
    use serde_json::{json, Value};
    use tandom_core::app_tools::{Content, ToolReply};

    use super::*;
    use crate::browser_panel::BrowserPanel;

    /// The script that does the work in the page (it installs itself once per page).
    const AGENT_JS: &str = include_str!("browser_agent.js");
    /// How long a page may take to load before the tool answers anyway.
    const LOAD_WAIT: Duration = Duration::from_secs(20);
    /// After an action, a moment for what it started (a navigation, a request) to begin.
    const SETTLE: Duration = Duration::from_millis(350);
    const POLL: Duration = Duration::from_millis(150);

    struct Tab {
        number: u32,
        browser: Entity<BrowserPanel>,
    }

    pub(super) async fn run(editor: &Entity<EditorPane>, name: &str, args: &Value, dir: &Path, cx: &mut AsyncWindowContext) -> ToolReply {
        let result = match name {
            "browser_tabs" => Ok(tabs(editor, cx)),
            "browser_open" => open(editor, args, dir, cx).await,
            "browser_close" => close(editor, args, cx),
            _ => match pick(editor, args, cx) {
                Ok(tab) => on_tab(editor, &tab, name, args, cx).await,
                Err(error) => Err(error),
            },
        };
        result.unwrap_or_else(ToolReply::error)
    }

    fn tabs(editor: &Entity<EditorPane>, cx: &mut AsyncWindowContext) -> ToolReply {
        let tabs = editor.read_with(cx, |editor, _| editor.browser_tabs());
        if tabs.is_empty() {
            return ToolReply::text("No browser tab is open in this worktree. browser_open opens one.");
        }
        let lines: Vec<String> = tabs
            .iter()
            .map(|(number, browser, shown)| {
                browser.read_with(cx, |browser, cx| {
                    let url = browser.url(cx).unwrap_or_else(|| "(empty)".into());
                    let title = browser.title_now().map(|t| format!(" \"{t}\"")).unwrap_or_default();
                    let mut notes = Vec::new();
                    if *shown {
                        notes.push("shown".to_string());
                    }
                    if browser.loading_now() {
                        notes.push("loading".into());
                    }
                    if let Some(error) = browser.load_error() {
                        notes.push(format!("failed to load: {error}"));
                    }
                    let notes = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join(", ")) };
                    format!("Tab {number}: {url}{title}{notes}")
                })
            })
            .collect();
        ToolReply::text(lines.join("\n"))
    }

    /// The tab `args.tab` names, else the one shown, else the last one opened.
    fn pick(editor: &Entity<EditorPane>, args: &Value, cx: &mut AsyncWindowContext) -> Result<Tab, String> {
        let tabs = editor.read_with(cx, |editor, _| editor.browser_tabs());
        if tabs.is_empty() {
            return Err("No browser tab is open in this worktree. Open a page with browser_open first.".into());
        }
        let found = match args.get("tab").and_then(Value::as_u64) {
            Some(want) => tabs.iter().find(|(number, _, _)| u64::from(*number) == want).ok_or_else(|| {
                let numbers: Vec<String> = tabs.iter().map(|(n, _, _)| n.to_string()).collect();
                format!("There is no browser tab {want}. The tabs: {}.", numbers.join(", "))
            })?,
            None => tabs.iter().find(|(_, _, shown)| *shown).or_else(|| tabs.iter().max_by_key(|(n, _, _)| *n)).expect("not empty"),
        };
        Ok(Tab { number: found.0, browser: found.1.clone() })
    }

    async fn open(editor: &Entity<EditorPane>, args: &Value, dir: &Path, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
        let url = args.get("url").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty()).ok_or("Say which address (url).")?.to_string();
        may_open(&url, dir)?;
        let tabs = editor.read_with(cx, |editor, _| editor.browser_tabs());
        let reuse = if args.get("new_tab").and_then(Value::as_bool).unwrap_or(false) {
            None
        } else if args.get("tab").is_some() {
            Some(pick(editor, args, cx)?)
        } else {
            // a tab on the same server, the shown one first
            let wanted = with_scheme(&url);
            let mut same: Vec<&(u32, Entity<BrowserPanel>, bool)> = tabs
                .iter()
                .filter(|(_, browser, _)| {
                    browser.read_with(cx, |browser, cx| browser.url(cx)).is_some_and(|open| tandom_core::dev_server::same_server(&open, &wanted))
                })
                .collect();
            same.sort_by_key(|(_, _, shown)| !*shown);
            same.first().map(|(number, browser, _)| Tab { number: *number, browser: browser.clone() })
        };
        let tab = match reuse {
            Some(tab) => {
                let (number, browser) = (tab.number, tab.browser.clone());
                cx.update(|window, cx| {
                    browser.update(cx, |browser, cx| browser.open_url(&url, window, cx));
                    editor.update(cx, |editor, cx| editor.show_browser_tab(number, window, cx));
                })
                .map_err(|_| "Tandom's window is closed.")?;
                tab
            }
            None => {
                let (number, browser) = cx
                    .update(|window, cx| editor.update(cx, |editor, cx| editor.open_browser_for_agent(&url, window, cx)))
                    .map_err(|_| "Tandom's window is closed.")?;
                Tab { number, browser }
            }
        };
        cx.background_executor().timer(SETTLE).await;
        let finished = wait_loaded(&tab.browser, LOAD_WAIT, cx).await;
        if let Some(error) = tab.browser.read_with(cx, |browser, _| browser.load_error()) {
            return Err(format!(
                "Tab {}: {url} did not load: {error}. If it is a dev server, is it running? (terminal_tabs and terminal_read show the terminals.)",
                tab.number
            ));
        }
        let status = agent(&tab.browser, "status", json!({}), cx).await?;
        let still = if finished { "" } else { "\n(It is still loading.)" };
        Ok(ToolReply::text(format!("Opened in browser tab {}.\n{}{still}", tab.number, text_of(&status))))
    }

    fn close(editor: &Entity<EditorPane>, args: &Value, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
        if args.get("tab").and_then(Value::as_u64).is_none() {
            return Err("Say which tab (its number from browser_tabs).".into());
        }
        let number = pick(editor, args, cx)?.number;
        let closed = cx
            .update(|window, cx| editor.update(cx, |editor, cx| editor.close_browser_for_agent(number, window, cx)))
            .map_err(|_| "Tandom's window is closed.")?;
        if !closed {
            return Err(format!("Browser tab {number} is the user's own; only tabs opened with browser_open can be closed."));
        }
        Ok(ToolReply::text(format!("Closed browser tab {number}.")))
    }

    /// How long the pointer in a recording takes to an element, before the agent clicks it.
    const POINTER_TRAVEL: Duration = Duration::from_millis(500);
    /// Below this a page is no phone's any more.
    const MIN_WIDTH: u64 = 200;

    async fn resize(editor: &Entity<EditorPane>, tab: &Tab, args: &Value, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
        let width = match args.get("width").filter(|width| !width.is_null()) {
            None => None,
            Some(width) => Some(width.as_u64().filter(|w| (MIN_WIDTH..=10_000).contains(w)).ok_or("width is a number of pixels, 200 or more.")? as u32),
        };
        let (number, browser) = (tab.number, &tab.browser);
        // a hidden tab is not laid out: bring it to the front, as for a screenshot
        cx.update(|window, cx| {
            browser.update(cx, |browser, cx| browser.set_page_width(width, cx));
            editor.update(cx, |editor, cx| editor.show_browser_tab(number, window, cx));
        })
        .map_err(|_| "Tandom's window is closed.")?;
        cx.background_executor().timer(Duration::from_millis(500)).await;
        let now = run_js(browser, "return String(innerWidth)", cx).await?.parse::<u32>().unwrap_or(0);
        let sized = now > 0 && width.is_none_or(|width| now.abs_diff(width) <= 2);
        if !sized && !browser.read_with(cx, |browser, _| browser.on_screen()) {
            return Ok(ToolReply::text(format!(
                "Browser tab {number} is not on screen (its worktree is not the one shown, or the editor or the window is hidden); it gets this width once it is."
            )));
        }
        let note = match width {
            Some(width) if now + 2 < width => format!("The tab is narrower than {width} px, so the page is {now} px wide now. The user can make the editor wider.\n"),
            _ => String::new(),
        };
        let status = agent(browser, "status", json!({}), cx).await?;
        Ok(ToolReply::text(format!("Browser tab {number}\n{note}{}", text_of(&status))))
    }

    async fn on_tab(editor: &Entity<EditorPane>, tab: &Tab, name: &str, args: &Value, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
        let browser = &tab.browser;
        let prefix = format!("Browser tab {}: ", tab.number);
        // a tab from the last run that nobody looked at yet
        if browser.update(cx, |browser, cx| browser.load_waiting(cx)) {
            cx.background_executor().timer(SETTLE).await;
            wait_loaded(browser, LOAD_WAIT, cx).await;
        }
        if name == "browser_navigate" {
            return act(editor, tab, name, args, &prefix, cx).await;
        }
        if name == "browser_record" && args.get("action").and_then(Value::as_str) == Some("stop") {
            return stop_recording(browser, &prefix, cx).await;
        }
        off_limits(browser, &prefix, cx).await?;
        if name == "browser_evaluate" {
            // a script can reach into another tab that this page opened
            let others: Vec<_> = editor.read_with(cx, |editor, _| editor.browser_tabs()).into_iter().filter(|(number, _, _)| *number != tab.number).collect();
            for (number, other, _) in others {
                if other.read_with(cx, |other, cx| other.holds_a_login(cx)).await {
                    return Err(format!("{prefix}the user is logging in on browser tab {number}, so no script can run now. The other tools work here."));
                }
            }
            browser.read_with(cx, |browser, _| browser.agent_scripts()).await;
        }
        let reply = act(editor, tab, name, args, &prefix, cx).await;
        // a login that was filled in meanwhile may be in the answer
        off_limits(browser, &prefix, cx).await?;
        reply
    }

    async fn stop_recording(browser: &Entity<BrowserPanel>, prefix: &str, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
        let saved = browser.update(cx, |browser, cx| browser.stop_demo(cx)).ok_or(format!("{prefix}you are not recording it."))?;
        let path = saved.await.map_err(|_| "The tab was closed.".to_string())??;
        let (size, path) = (crate::image_view::file_size(std::fs::metadata(&path).map_or(0, |meta| meta.len())), path.display());
        Ok(ToolReply::text(format!(
            "{prefix}recorded ({size}), in {path}. Tandom adds it to the pull request the user opens. If you open it yourself, or it is open already, on GitHub: gh pr edit <url> --attach '{path}'."
        )))
    }

    /// Fails while a login is filled in on the page.
    async fn off_limits(browser: &Entity<BrowserPanel>, prefix: &str, cx: &mut AsyncWindowContext) -> Result<(), String> {
        if browser.read_with(cx, |browser, cx| browser.holds_a_login(cx)).await {
            return Err(format!("{prefix}the user opened their password manager on this page, or a password is filled in, so it is off limits. It is available again once they are past it; browser_open can open another page."));
        }
        Ok(())
    }

    async fn act(editor: &Entity<EditorPane>, tab: &Tab, name: &str, args: &Value, prefix: &str, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
        let browser = &tab.browser;
        match name {
            "browser_navigate" => {
                let action = args.get("action").and_then(Value::as_str).unwrap_or_default();
                if !matches!(action, "back" | "forward" | "reload") {
                    return Err("action is back, forward or reload.".into());
                }
                let went = browser.update(cx, |browser, cx| browser.go(action, cx));
                if !went {
                    return Err(format!("{prefix}there is no page to go {action} to."));
                }
                cx.background_executor().timer(SETTLE).await;
                wait_loaded(browser, LOAD_WAIT, cx).await;
                if let Some(error) = browser.read_with(cx, |browser, _| browser.load_error()) {
                    return Err(format!("{prefix}the page did not load: {error}"));
                }
                let status = agent(browser, "status", json!({}), cx).await?;
                Ok(ToolReply::text(text_of(&status)))
            }
            "browser_snapshot" => {
                wait_loaded(browser, LOAD_WAIT, cx).await;
                let answer = agent(browser, "snapshot", json!({ "selector": args.get("selector") }), cx).await?;
                let mut text = format!("Browser tab {}\n", tab.number);
                if let Some(error) = browser.read_with(cx, |browser, _| browser.load_error()) {
                    text.push_str(&format!("The last page asked for did not load: {error}\n"));
                }
                text.push_str(&text_of(&answer));
                Ok(ToolReply::text(text))
            }
            "browser_console" => {
                let answer = agent(browser, "console", json!({ "errors_only": args.get("errors_only"), "clear": args.get("clear") }), cx).await?;
                Ok(ToolReply::text(format!("{prefix}{}", text_of(&answer))))
            }
            "browser_network" => {
                let answer = agent(browser, "network", args.clone(), cx).await?;
                Ok(ToolReply::text(format!("{prefix}{}", text_of(&answer))))
            }
            "browser_resize" => resize(editor, tab, args, cx).await,
            "browser_record" => {
                if args.get("action").and_then(Value::as_str) != Some("start") {
                    return Err("action is start or stop.".into());
                }
                if !app_tools::records() {
                    return Err("The user turned off videos for pull requests in Tandom's settings. Go on without one.".into());
                }
                wait_loaded(browser, LOAD_WAIT, cx).await;
                cx.update(|window, cx| browser.update(cx, |browser, cx| browser.record_demo(window, cx))).map_err(|_| "Tandom's window is closed.")??;
                Ok(ToolReply::text(format!("{prefix}recording. Do the steps to show, then stop.")))
            }
            "browser_screenshot" => screenshot(editor, tab, args, cx).await,
            "browser_click" | "browser_type" | "browser_select" | "browser_press_key" | "browser_scroll" => {
                let tool = &name["browser_".len()..];
                let tool = if tool == "press_key" { "press" } else { tool };
                wait_loaded(browser, LOAD_WAIT, cx).await;
                // the user may have filled in a login during the wait
                off_limits(browser, prefix, cx).await?;
                // the pointer in a recording gets there first
                let shown = browser.read_with(cx, |browser, _| browser.is_recording_demo()) && matches!(tool, "click" | "type" | "select");
                if shown {
                    let at = agent(browser, "where", args.clone(), cx).await.unwrap_or_default();
                    if let (Some(x), Some(y)) = (at["x"].as_f64(), at["y"].as_f64()) {
                        browser.update(cx, |browser, _| browser.point_demo(x, y));
                        cx.background_executor().timer(POINTER_TRAVEL).await;
                        browser.update(cx, |browser, _| browser.click_demo(x, y));
                    }
                }
                let done = agent(browser, tool, args.clone(), cx).await?;
                let typed = match tool {
                    "type" => Some(args.get("text").and_then(Value::as_str).unwrap_or_default()),
                    "press" => Some(args.get("key").and_then(Value::as_str).filter(|key| key.chars().count() == 1).unwrap_or_default()),
                    _ => None,
                };
                if let Some(typed) = typed {
                    browser.read_with(cx, |browser, _| browser.agent_typed(typed)).await;
                }
                cx.background_executor().timer(SETTLE).await;
                let finished = wait_loaded(browser, LOAD_WAIT, cx).await;
                // a page that is gone answers no more: run `after` in the new one
                let after = agent(browser, "after", json!({ "mark": done.get("mark") }), cx).await.map(|a| text_of(&a)).unwrap_or_default();
                let did = done.get("did").and_then(Value::as_str).unwrap_or("Done.");
                let mut text = format!("{did}\n{after}");
                if let Some(error) = browser.read_with(cx, |browser, _| browser.load_error()) {
                    text.push_str(&format!("\nA page did not load: {error}"));
                }
                if !finished {
                    text.push_str("\n(A page is still loading.)");
                }
                Ok(ToolReply::text(text))
            }
            "browser_fill_form" => {
                wait_loaded(browser, LOAD_WAIT, cx).await;
                // the user may have filled in a login during the wait
                off_limits(browser, prefix, cx).await?;
                let mark = agent(browser, "mark", json!({}), cx).await?;
                let selector = args.get("selector").and_then(Value::as_str);
                let filled = browser.update(cx, |browser, cx| browser.fill_form(selector, cx));
                let filled = filled.ok_or(format!("{prefix}the form can not be filled in now: the user is pointing at an element, or it is being filled in already."))?;
                let filled = filled.await.map_err(|_| "The tab was closed.".to_string())??;
                // what the page logged meanwhile
                let after = agent(browser, "after", json!({ "mark": mark }), cx).await.map(|a| text_of(&a)).unwrap_or_default();
                Ok(ToolReply::text(format!("{prefix}{}\n{after}", filled.report())))
            }
            "browser_wait_for" => {
                let (text, selector) = (args.get("text").and_then(Value::as_str), args.get("selector").and_then(Value::as_str));
                if text.is_none() && selector.is_none() {
                    return Err("Say what to wait for: text or selector.".into());
                }
                let gone = args.get("gone").and_then(Value::as_bool).unwrap_or(false);
                let seconds = args.get("timeout_seconds").and_then(Value::as_f64).unwrap_or(10.).clamp(0.1, 60.);
                let started = Instant::now();
                let what = text.map(|t| format!("the text \"{t}\"")).or_else(|| selector.map(|s| s.to_string())).unwrap_or_default();
                loop {
                    if !browser.read_with(cx, |browser, _| browser.loading_now()) {
                        // a page between two loads has no script to answer: try again
                        if let Ok(answer) = agent(browser, "check", json!({ "text": text, "selector": selector }), cx).await {
                            if answer.get("found").and_then(Value::as_bool).unwrap_or(false) != gone {
                                let took = started.elapsed().as_secs_f64();
                                let state = if gone { "is gone" } else { "is there" };
                                return Ok(ToolReply::text(format!("{prefix}{what} {state} (after {took:.1} s).")));
                            }
                        }
                    }
                    if started.elapsed().as_secs_f64() >= seconds {
                        let state = if gone { "was still there" } else { "did not show up" };
                        return Err(format!("{prefix}{what} {state} within {seconds} s. browser_snapshot shows what the page has."));
                    }
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                }
            }
            "browser_evaluate" => {
                let script = args.get("script").and_then(Value::as_str).ok_or("Say what to run (script).")?;
                evaluate(browser, script, cx).await.map(ToolReply::text)
            }
            _ => Err(format!("Unknown tool {name}.")),
        }
    }

    async fn screenshot(editor: &Entity<EditorPane>, tab: &Tab, args: &Value, cx: &mut AsyncWindowContext) -> Result<ToolReply, String> {
        let browser = &tab.browser;
        wait_loaded(browser, LOAD_WAIT, cx).await;
        if args.get("ref").is_some() || args.get("selector").is_some() || args.get("name").is_some() {
            agent(browser, "reveal", args.clone(), cx).await?;
        }
        // A hidden tab does not draw: bring it to the front of its pane (the keyboard focus
        // stays where it is).
        if !browser.read_with(cx, |browser, _| browser.on_screen()) {
            let number = tab.number;
            cx.update(|window, cx| editor.update(cx, |editor, cx| editor.show_browser_tab(number, window, cx))).map_err(|_| "Tandom's window is closed.")?;
            cx.background_executor().timer(Duration::from_millis(400)).await;
        } else {
            cx.background_executor().timer(Duration::from_millis(150)).await;
        }
        if !browser.read_with(cx, |browser, _| browser.on_screen()) {
            return Err(format!(
                "Browser tab {} is not on screen (its worktree is not the one shown, or the editor is hidden), so there is nothing to take a picture of. browser_snapshot reads the page anyway.",
                tab.number
            ));
        }
        let mut picture = take(browser, cx).await;
        // one flat colour: most likely it had not drawn yet
        if picture.as_ref().is_none_or(|(_, data)| crate::browser_panel::is_flat_png(data)) {
            cx.background_executor().timer(Duration::from_millis(1200)).await;
            picture = take(browser, cx).await.or(picture);
        }
        let Some((media_type, data)) = picture else {
            return Err(format!("Browser tab {}: no screenshot could be taken.", tab.number));
        };
        let status = agent(browser, "status", json!({}), cx).await.map(|s| text_of(&s)).unwrap_or_default();
        Ok(ToolReply {
            content: vec![Content::Text(format!("Browser tab {}\n{status}", tab.number)), Content::Image { media_type: media_type.to_string(), data }],
            is_error: false,
        })
    }

    async fn take(browser: &Entity<BrowserPanel>, cx: &mut AsyncWindowContext) -> Option<(&'static str, Vec<u8>)> {
        let receiver = browser.read_with(cx, |browser, _| browser.screenshot());
        receiver.await.ok().flatten()
    }

    /// Waits until the tab has loaded, at most `max`; false when it is still loading.
    async fn wait_loaded(browser: &Entity<BrowserPanel>, max: Duration, cx: &mut AsyncWindowContext) -> bool {
        let started = Instant::now();
        loop {
            if !browser.read_with(cx, |browser, _| browser.loading_now()) {
                return true;
            }
            if started.elapsed() >= max {
                return false;
            }
            cx.background_executor().timer(POLL).await;
        }
    }

    /// Runs tool `name` of `browser_agent.js` in the page; its answer, or its `error`.
    async fn agent(browser: &Entity<BrowserPanel>, name: &str, args: Value, cx: &mut AsyncWindowContext) -> Result<Value, String> {
        let body = format!("{AGENT_JS}\nreturn JSON.stringify(window.__tandomAgent.run({}, {}));", json!(name), args);
        let answer = run_js(browser, &body, cx).await?;
        let value: Value = serde_json::from_str(&answer).map_err(|_| "The page gave no answer (it may have been loading).".to_string())?;
        match value.get("error").and_then(Value::as_str) {
            Some(error) => Err(error.to_string()),
            None => Ok(value),
        }
    }

    async fn run_js(browser: &Entity<BrowserPanel>, body: &str, cx: &mut AsyncWindowContext) -> Result<String, String> {
        let receiver = browser.read_with(cx, |browser, _| browser.call_js(body));
        match receiver.await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(error)) => Err(format!("The page could not run it: {error}")),
            Err(_) => Err("The page went away before it answered.".into()),
        }
    }

    /// `browser_evaluate`: `script` as an expression, else as a function body. The page parses
    /// it ([`AGENT_JS`]'s `evaluate`); only when its Content-Security-Policy forbids that is
    /// the script sent as it is.
    async fn evaluate(browser: &Entity<BrowserPanel>, script: &str, cx: &mut AsyncWindowContext) -> Result<String, String> {
        let body = format!("{AGENT_JS}\nreturn JSON.stringify(await window.__tandomAgent.evaluate({}));", json!(script));
        let answer = run_js(browser, &body, cx).await?;
        let value: Value = serde_json::from_str(&answer).map_err(|_| "The page gave no answer.".to_string())?;
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Err(error.to_string());
        }
        if value.get("blocked").is_none() {
            return Ok(text_of(&value));
        }
        let wrap = |inner: String| {
            format!(
                "{AGENT_JS}\nlet __tandomValue;\ntry {{ __tandomValue = await (async () => {{ {inner} }})(); }} catch (e) {{ return JSON.stringify({{ error: 'The script threw ' + window.__tandomAgent.show(e) }}); }}\nreturn JSON.stringify({{ text: window.__tandomAgent.serialize(__tandomValue) }});"
            )
        };
        // A syntax error keeps all of it from running, so the second try is safe.
        let answer = match run_js(browser, &wrap(format!("return ({script}\n);")), cx).await {
            Ok(answer) => answer,
            Err(_) => run_js(browser, &wrap(format!("{script}\n")), cx).await?,
        };
        let value: Value = serde_json::from_str(&answer).map_err(|_| "The page gave no answer.".to_string())?;
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Err(error.to_string());
        }
        Ok(text_of(&value))
    }

    fn text_of(answer: &Value) -> String {
        answer.get("text").and_then(Value::as_str).unwrap_or_default().to_string()
    }

    /// Whether an agent working in `dir` may open `url`: a web page, or a file of its own
    /// worktree. These tools run without asking, so any other file would be a way around the
    /// permission Claude needs to read it.
    pub(super) fn may_open(url: &str, dir: &Path) -> Result<(), String> {
        let scheme = match tandom_core::dev_server::split_scheme(url) {
            Some((scheme, _)) => scheme.to_ascii_lowercase(),
            None => return Ok(()), // `localhost:5173`: gets http(s)
        };
        match scheme.as_str() {
            "http" | "https" => Ok(()),
            "file" => {
                use objc2_foundation::{NSString, NSURL};
                let path = NSURL::URLWithString(&NSString::from_str(url)).and_then(|url| url.path()).map(|path| path.to_string());
                // without links, `..` and other names for the same folder
                let path = path.and_then(|path| Path::new(&path).canonicalize().ok());
                match (path, dir.canonicalize()) {
                    (Some(path), Ok(dir)) if path.starts_with(&dir) => Ok(()),
                    _ => Err(format!("{url} is not a file in this worktree ({}); the browser tools only open those and web pages.", dir.display())),
                }
            }
            _ => Err(format!("The browser tools open http and https addresses, not {scheme}://.")),
        }
    }

    /// `localhost:5173` as the browser loads it, to compare servers.
    fn with_scheme(url: &str) -> String {
        if tandom_core::dev_server::split_scheme(url).is_some() {
            url.to_string()
        } else {
            format!("http://{url}")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde_json::json;

    use super::{file_arg, input_of, pick_view};

    #[cfg(target_os = "macos")]
    #[test]
    fn an_agent_opens_web_pages_and_files_of_its_worktree_only() {
        use super::browser::may_open;
        let root = std::env::temp_dir().join(format!("tandom may open {}", std::process::id()));
        let dir = root.join("ticket");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.html"), "a").unwrap();
        std::fs::write(root.join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(root.join("secret"), dir.join("link")).unwrap();
        let file = |path: &str| format!("file://{}/{path}", root.display()).replace(' ', "%20");
        for ok in ["localhost:5173", "localhost:5173/login?next=http://localhost:5173/", "http://localhost:5173/a", "HTTPS://example.com", &file("ticket/a.html")] {
            assert_eq!(may_open(ok, &dir), Ok(()), "{ok}");
        }
        for bad in [&file("secret"), &file("ticket/../secret"), &file("ticket/%2E%2E/secret"), &file("ticket/link"), "FILE:///etc/hosts", "ftp://x/y"] {
            assert!(may_open(bad, &dir).is_err(), "{bad}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_shown_file_is_in_the_worktree() {
        let root = std::env::temp_dir().join(format!("tandom file arg {}", std::process::id()));
        let dir = root.join("ticket");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "a").unwrap();
        std::fs::write(root.join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(root.join("secret"), dir.join("link")).unwrap();
        let file = |path: &str| file_arg(&dir, &json!({ "path": path }));
        assert_eq!(file("src/a.rs"), Ok(dir.join("src/a.rs")));
        assert_eq!(file("./src/../src/a.rs"), Ok(dir.join("src/a.rs")));
        assert_eq!(file(&dir.join("src/a.rs").display().to_string()), Ok(dir.join("src/a.rs")));
        let real = dir.canonicalize().unwrap().join("src/a.rs").display().to_string();
        assert_eq!(file(&real), Ok(dir.join("src/a.rs")));
        // a deleted file still has changes to show
        assert_eq!(file("src/gone.rs"), Ok(dir.join("src/gone.rs")));
        for bad in ["../secret", "src/../../secret", "/etc/hosts", "link", "", " "] {
            assert!(file(bad).is_err(), "{bad}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn input_is_one_line_and_known_keys() {
        let keys = |keys: &[&str]| keys.iter().map(|key| key.to_string()).collect::<Vec<_>>();
        assert_eq!(input_of(&json!({ "text": "y" })), Ok(("y".into(), keys(&["enter"]))));
        assert_eq!(input_of(&json!({ "text": "y", "keys": [] })), Ok(("y".into(), keys(&[]))));
        assert_eq!(input_of(&json!({ "keys": ["Down", "enter"] })), Ok((String::new(), keys(&["down", "enter"]))));
        for bad in [json!({}), json!({ "text": "a\nb" }), json!({ "keys": ["ctrl+c"] }), json!({ "keys": [1] })] {
            assert!(input_of(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn calls_go_to_the_deepest_worktree_holding_the_folder() {
        let views = [(PathBuf::from("/p/acme"), "workspace"), (PathBuf::from("/p/acme/LOGIN-42"), "ticket"), (PathBuf::from("/p/other"), "other")];
        let pick = |dir: &str| pick_view(views.iter().map(|(p, v)| (p, v)), Path::new(dir)).copied();
        assert_eq!(pick("/p/acme/LOGIN-42"), Some("ticket"));
        assert_eq!(pick("/p/acme/LOGIN-42/backend"), Some("ticket"));
        assert_eq!(pick("/p/acme"), Some("workspace"));
        assert_eq!(pick("/p/acme-2"), None);
    }
}
