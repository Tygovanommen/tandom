//! The agents' tools for workspaces and worktrees (`workspace_*` and `worktree_*` of
//! `tandom_core::app_tools`): list them, open and close a workspace, show, create and finish a
//! worktree.
//!
//! They do what the rail and the dialogs do, with two differences. Nobody may be looking, so what
//! would lose something is refused instead of asked about, and the user can still do it in Tandom.
//! And an agent can not finish the worktree it runs in: that would stop itself. Closing its own
//! workspace does stop it, so that waits until its turn has ended ([`close_after_turn`]).

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt as _;
use gpui_kit::*;
use serde_json::Value;
use tandom_core::api::{self, ProblemKind, RepoChoice, SetupRun, Ticket, Workspace};
use tandom_core::app_tools::{ToolCall, ToolReply};
use tandom_core::drafts::{DraftPrompt, SessionDraft};
use tandom_core::{chat_tools, config, model};

use super::Shell;
use crate::app_tools::{owns, pick_view};
use crate::toast::{Countdown as _, LONG};

/// Creating and finishing go on after this; the agent is told so before its call times out
/// (`tandom_core::app_tools::CALL_TIMEOUT`).
const JOB_WAIT: Duration = Duration::from_secs(100);
/// How long the app may take to find what was just made or opened on disk.
const SHOWN_WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);
/// An agent that closes its own workspace is given this long after its turn: a turn that follows at
/// once (a queued message) counts as the same work.
const TURN_OVER: Duration = Duration::from_secs(1);

const CLOSED: &str = "Tandom's window is closed.";

type Reply = Result<ToolReply, String>;

/// Runs one of the tools for the agent that works in `dir`.
pub(crate) async fn run(shell: &WeakEntity<Shell>, name: &str, args: &Value, dir: &Path, cx: &mut AsyncWindowContext) -> Reply {
    match name {
        "workspace_list" => shell.read_with(cx, |shell, cx| ToolReply::text(shell.describe_workspaces(dir, cx))).map_err(|_| CLOSED.to_string()),
        "workspace_open" => workspace_open(shell, args, dir, cx).await,
        "workspace_close" => workspace_close(shell, args, dir, cx),
        "worktree_open" => worktree_open(shell, args, dir, cx),
        "worktree_create" => worktree_create(shell, args, dir, cx).await,
        "worktree_finish" => worktree_finish(shell, args, dir, cx).await,
        _ => Err(format!("Unknown tool: {name}")),
    }
}

/// `call` with the worktree it is for as its folder: a chat is in none, and names it.
pub(crate) fn placed(shell: &WeakEntity<Shell>, mut call: ToolCall, cx: &mut AsyncWindowContext) -> Result<ToolCall, String> {
    if chat_tools::is_chat(&call.dir) && chat_tools::needs_worktree(&call.name) {
        let ticket = shell.read_with(cx, |shell, _| shell.worktree_arg(&call.args, &call.dir)).map_err(|_| CLOSED)??;
        call.dir = ticket.dir;
    }
    Ok(call)
}

/// Argument `name` as text; `None` when it is not given or empty.
fn text_arg<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty())
}

/// `given` as a folder, when it is an absolute path or starts with `~`.
fn path_of(given: &str) -> Option<PathBuf> {
    let path = api::expand_tilde(given).unwrap_or_else(|| PathBuf::from(given));
    if !path.is_absolute() {
        return None;
    }
    if path.components().any(|part| part == Component::ParentDir) {
        return path.canonicalize().ok();
    }
    // without a slash at the end, as the app writes it
    Some(path.components().collect())
}

/// Which of `items` (name and folder) `given` is: its folder, else its name in any case.
/// `what` is what they are called in the error.
fn pick(what: &str, items: &[(String, PathBuf)], given: &str) -> Result<usize, String> {
    if let Some(path) = path_of(given) {
        return items.iter().position(|(_, dir)| *dir == path).ok_or_else(|| format!("There is no {what} in {}.", path.display()));
    }
    let named: Vec<usize> = (0..items.len()).filter(|ix| items[*ix].0.eq_ignore_ascii_case(given)).collect();
    match named[..] {
        [ix] => Ok(ix),
        [] => {
            let names: Vec<&str> = items.iter().map(|(name, _)| name.as_str()).collect();
            Err(format!("There is no {what} called {given}. There are: {}.", names.join(", ")))
        }
        _ => {
            let dirs: Vec<String> = named.iter().map(|ix| items[*ix].1.display().to_string()).collect();
            Err(format!("More than one {what} is called {given}. Give its folder: {}.", dirs.join(", ")))
        }
    }
}

/// The repos a new worktree gets a checkout of: `asked`, or all of them.
fn choices(repos: &[String], asked: Option<&Vec<Value>>, base: Option<&str>) -> Result<Vec<RepoChoice>, String> {
    let asked: Option<Vec<&str>> = match asked {
        Some(asked) => Some(asked.iter().map(|repo| repo.as_str().ok_or("repos is a list of names.")).collect::<Result<_, _>>()?),
        None => None,
    };
    if let Some(unknown) = asked.iter().flatten().find(|repo| !repos.iter().any(|known| known == *repo)) {
        return Err(format!("There is no repo called {unknown} here. The repos: {}.", repos.join(", ")));
    }
    Ok(repos
        .iter()
        .map(|repo| RepoChoice {
            repo: repo.clone(),
            worktree: asked.as_ref().is_none_or(|asked| asked.contains(&repo.as_str())),
            base_branch: base.map(str::to_string),
        })
        .collect())
}

impl Shell {
    /// The workspace and worktree the agent in `dir` runs in; `None` for a chat.
    fn worktree_of_agent(&self, dir: &Path) -> Option<(usize, &Ticket)> {
        if self.is_chats(dir) {
            return None;
        }
        let all: Vec<(usize, &Ticket)> = self.workspaces.iter().enumerate().flat_map(|(ix, ws)| ws.tickets.iter().map(move |ticket| (ix, ticket))).collect();
        pick_view(all.iter().map(|found| (&found.1.dir, found)), dir).copied()
    }

    fn workspace_named(&self, given: &str) -> Result<usize, String> {
        let items: Vec<(String, PathBuf)> = self.workspaces.iter().map(|ws| (ws.name.clone(), ws.root.clone())).collect();
        pick("workspace", &items, given)
    }

    /// The workspace a call is about (`workspace`), else the agent's own.
    fn workspace_arg(&self, args: &Value, dir: &Path) -> Result<usize, String> {
        match text_arg(args, "workspace") {
            Some(given) => self.workspace_named(given),
            None => self.worktree_of_agent(dir).map(|(ix, _)| ix).ok_or_else(|| "Say which workspace (workspace).".to_string()),
        }
    }

    /// The worktree a call is about (`worktree`, in `workspace`).
    fn worktree_arg(&self, args: &Value, dir: &Path) -> Result<Ticket, String> {
        let given = text_arg(args, "worktree").ok_or("Say which worktree (worktree).")?;
        // a folder says it all; a name is one of the workspace, or of any when there is none to go by
        let any = path_of(given).is_some() || self.is_chats(dir) && text_arg(args, "workspace").is_none();
        let tickets: Vec<&Ticket> = match any {
            true => self.workspaces.iter().flat_map(|ws| &ws.tickets).collect(),
            false => self.workspaces[self.workspace_arg(args, dir)?].tickets.iter().collect(),
        };
        let items: Vec<(String, PathBuf)> = tickets.iter().map(|ticket| (ticket.name.clone(), ticket.dir.clone())).collect();
        pick("worktree", &items, given).map(|ix| tickets[ix].clone())
    }

    fn describe_workspaces(&self, dir: &Path, cx: &App) -> String {
        let own = self.worktree_of_agent(dir).map(|(_, ticket)| ticket.dir.clone());
        let mut lines = Vec::new();
        for ws in &self.workspaces {
            let open = if self.state.rail.contains(&ws.root) { "open" } else { "closed" };
            lines.push(format!("{} ({open}) in {}", ws.name, ws.root.display()));
            for ticket in &ws.tickets {
                let view = self.views.get(&ticket.dir);
                let mut notes = Vec::new();
                if view.is_some() {
                    notes.push("open");
                }
                if self.active.as_ref() == Some(&ticket.dir) {
                    notes.push("on the user's screen");
                }
                if own.as_ref() == Some(&ticket.dir) {
                    notes.push("you are here");
                } else if view.is_some_and(|view| !view.claude.read(cx).busy_sessions().is_empty()) {
                    notes.push("an agent is working");
                }
                let notes = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join(", ")) };
                lines.push(format!("  - {}{notes} in {}", ticket.name, ticket.dir.display()));
            }
        }
        if lines.is_empty() {
            return "Tandom knows no workspaces.".into();
        }
        if self.is_chats(dir) {
            lines.push(format!("\n{}", self.describe_screen(cx)));
        }
        lines.join("\n")
    }

    /// What the user has on screen, for a chat.
    fn describe_screen(&self, cx: &App) -> String {
        let found = self.active.as_ref().and_then(|dir| Some((self.find_ticket(dir)?, self.views.get(dir)?)));
        let Some(((ix, ticket), view)) = found else {
            return "On the user's screen: no worktree.".into();
        };
        let mut lines = vec![format!("On the user's screen: {} of {} in {}", ticket.name, self.workspaces[ix].name, ticket.dir.display())];
        let editor = view.editor.read(cx);
        if self.state.agentic_mode {
            lines.push("  - agentic mode: its agents fill the window, without the editor".into());
        } else if let Some(tab) = editor.active_in_words(cx) {
            lines.push(format!("  - the tab in front: {tab}"));
        }
        #[cfg(target_os = "macos")]
        for (number, browser, _) in editor.browser_tabs() {
            let browser = browser.read(cx);
            let title = browser.title_now().map(|title| format!(" \"{title}\"")).unwrap_or_default();
            lines.push(format!("  - browser tab {number}:{title} {}", browser.url(cx).unwrap_or_else(|| "(empty)".into())));
        }
        for (label, _, busy, _) in view.terminal.read(cx).agent_tabs(cx) {
            lines.push(format!("  - terminal tab \"{label}\": {}", if busy { "a command is running" } else { "at the prompt" }));
        }
        lines.join("\n")
    }

    /// What dropping the panels of `tickets` would stop or lose, a line each. Saves their files first,
    /// as the dialogs do.
    fn in_the_way(&self, tickets: &[Ticket], cx: &mut Context<Self>) -> Vec<String> {
        let mut lines = Vec::new();
        for ticket in tickets {
            let Some(view) = self.views.get(&ticket.dir) else {
                continue;
            };
            let name = &ticket.name;
            view.editor.update(cx, |editor, cx| editor.save_all_now(cx));
            lines.extend(view.claude.read(cx).busy_sessions().into_iter().map(|(agent, title)| working_line(name, agent, &title)));
            lines.extend(view.terminal.read(cx).busy_tabs(cx).into_iter().map(|tab| format!("{name}: a command runs in the terminal tab \"{tab}\"")));
            lines.extend(view.editor.read(cx).unsaved(cx).into_iter().map(|(path, _)| format!("{name}: {} is not saved", path.display())));
            if !view.claude.read(cx).drafts(cx).is_empty() {
                lines.push(format!("{name}: the agent's input has text that was not sent"));
            }
        }
        lines
    }

    /// [`Self::in_the_way`] of closing a workspace. An agent in `own`, the worktree of the one that
    /// asks, is that agent itself and may be stopped; a second one there may not.
    fn in_the_way_of_close(&self, tickets: &[Ticket], own: Option<&Path>, cx: &mut Context<Self>) -> Vec<String> {
        let mut lines = self.in_the_way(tickets, cx);
        let own = tickets.iter().find(|ticket| Some(ticket.dir.as_path()) == own);
        if let Some((ticket, view)) = own.and_then(|ticket| Some((ticket, self.views.get(&ticket.dir)?))) {
            if let [(agent, title)] = view.claude.read(cx).busy_sessions().as_slice() {
                let itself = working_line(&ticket.name, agent, title);
                lines.retain(|line| *line != itself);
            }
        }
        lines
    }

    /// Opens a worktree an agent made, without taking the user there unless `show`: `prompt` waits
    /// in its input and its setup commands run in its terminal. Gives the names of their tabs.
    fn open_made(&mut self, dir: &Path, setup: Vec<SetupRun>, prompt: Option<String>, show: bool, window: &mut Window, cx: &mut Context<Self>) -> Vec<String> {
        let Some((ws_ix, ticket)) = self.find_ticket(dir) else {
            return Vec::new();
        };
        let ticket = ticket.clone();
        let root = self.workspaces[ws_ix].root.clone();
        if let Some(text) = prompt {
            // its view takes it when it opens, like what was not sent in the last run
            let input = DraftPrompt { text, attachments: Vec::new() };
            self.drafts.insert(api::AppState::key(dir), vec![SessionDraft { input, ..Default::default() }]);
        }
        let accent = self.workspace_accent(ws_ix);
        self.ensure_view(&ticket, &root, accent, window, cx);
        self.add_to_rail(&root);
        let mut tabs = Vec::new();
        if let Some(terminal) = self.views.get(dir).map(|view| view.terminal.clone()) {
            for run in setup {
                // `agent_run` leaves the keyboard focus where it is
                match terminal.update(cx, |terminal, cx| terminal.agent_run(&run.dir, &run.command, window, cx)) {
                    Ok((label, ..)) => tabs.push(label),
                    Err(error) => tandom_core::log::warn(&format!("The setup of {} did not start: {error}", run.repo)),
                }
            }
        }
        if show {
            self.activate(dir.to_path_buf(), window, cx);
        }
        self.save_state(cx);
        cx.notify();
        tabs
    }
}

fn working_line(worktree: &str, agent: &str, title: &str) -> String {
    format!("{worktree}: {agent} is working in \"{title}\"")
}

/// Waits until `is` holds of the shell; false when it took too long.
async fn until(shell: &WeakEntity<Shell>, cx: &mut AsyncWindowContext, is: impl Fn(&Shell) -> bool) -> bool {
    let begun = Instant::now();
    while begun.elapsed() < SHOWN_WAIT {
        match shell.read_with(cx, |shell, _| is(shell)) {
            Ok(true) => return true,
            Ok(false) => cx.background_executor().timer(POLL).await,
            Err(_) => return false,
        }
    }
    false
}

/// The answer of a job that runs on its own, or `still` when it takes longer than a call may.
async fn answer_of(job: async_channel::Receiver<Reply>, still: String, cx: &mut AsyncWindowContext) -> Reply {
    let begun = Instant::now();
    while begun.elapsed() < JOB_WAIT {
        match job.try_recv() {
            Ok(reply) => return reply,
            Err(async_channel::TryRecvError::Closed) => return Err(CLOSED.into()),
            Err(async_channel::TryRecvError::Empty) => cx.background_executor().timer(POLL).await,
        }
    }
    Ok(ToolReply::text(still))
}

async fn workspace_open(shell: &WeakEntity<Shell>, args: &Value, agent: &Path, cx: &mut AsyncWindowContext) -> Reply {
    let given = text_arg(args, "workspace").ok_or("Say which workspace (workspace).")?;
    let known = shell
        .update_in(cx, |shell, window, cx| {
            let ix = shell.workspace_named(given)?;
            shell.switch_workspace(ix, window, cx);
            shell.chats_aside(agent, cx);
            Ok::<_, String>(shell.workspaces[ix].name.clone())
        })
        .map_err(|_| CLOSED)?;
    let dir = match (known, path_of(given)) {
        (Ok(name), _) => return Ok(ToolReply::text(format!("Opened {name}; the user sees it now."))),
        (Err(_), Some(dir)) => dir,
        (Err(error), None) => return Err(format!("{error} To open another folder, give its absolute path.")),
    };
    let found = cx.background_executor().spawn({
        let dir = dir.clone();
        async move { api::load_folder(&dir) }
    });
    let ws = found.await.ok_or_else(|| format!("{} is not a folder.", dir.display()))?;
    let (name, root) = (ws.name.clone(), ws.root.clone());
    shell
        .update_in(cx, |shell, window, cx| {
            shell.open_loaded_folder(dir.clone(), ws, window, cx);
            shell.chats_aside(agent, cx);
        })
        .map_err(|_| CLOSED)?;
    // it can also be a worktree of a workspace that is known
    let shown = until(shell, cx, |shell| {
        shell.active.as_ref() == Some(&dir) || shell.active_workspace().is_some_and(|(_, ws)| ws.root == root)
    });
    if !shown.await {
        return Err(format!("{} did not open.", dir.display()));
    }
    Ok(ToolReply::text(format!("Opened {name} ({}); the user sees it now.", dir.display())))
}

fn workspace_close(shell: &WeakEntity<Shell>, args: &Value, dir: &Path, cx: &mut AsyncWindowContext) -> Reply {
    let given = text_arg(args, "workspace").ok_or("Say which workspace (workspace).")?;
    shell
        .update_in(cx, |shell, window, cx| {
            let ix = shell.workspace_named(given)?;
            let ws = shell.workspaces[ix].clone();
            if !shell.state.rail.contains(&ws.root) && !ws.tickets.iter().any(|ticket| shell.views.contains_key(&ticket.dir)) {
                return Ok(ToolReply::text(format!("{} is not open.", ws.name)));
            }
            let own = shell.worktree_of_agent(dir).filter(|(own, _)| *own == ix).map(|(_, ticket)| ticket.dir.clone());
            let lines = shell.in_the_way_of_close(&ws.tickets, own.as_deref(), cx);
            if !lines.is_empty() {
                return Err(format!("Not closed, because this would be stopped or lost:\n{}\nThe user can close it on the rail.", lines.join("\n")));
            }
            if let Some(own) = own {
                close_after_turn(ws.root.clone(), own, window, cx);
                return Ok(ToolReply::text(format!(
                    "{} closes as soon as your turn ends, and that stops you and what you left running in the background. Finish your answer now and start nothing new. Nothing on disk changes, and this conversation is there again when the user opens the workspace.",
                    ws.name
                )));
            }
            shell.close_workspace(ix, window, cx);
            let text = format!("Closed {}. Nothing on disk changed; workspace_open with {} opens it again.", ws.name, ws.root.display());
            Ok(ToolReply::text(text))
        })
        .map_err(|_| CLOSED)?
}

/// Closes the workspace at `root` once the agent that asked for it, in its worktree `own`, is done
/// with its turn: its answer still arrives. Stays open, and tells the user why, when they typed a
/// message there meanwhile or something else came up that closing would stop or lose.
fn close_after_turn(root: PathBuf, own: PathBuf, window: &mut Window, cx: &mut Context<Shell>) {
    cx.spawn_in(window, async move |shell, cx| {
        let mut over: Option<Instant> = None;
        loop {
            cx.background_executor().timer(POLL).await;
            // `None`: closed by hand meanwhile
            let state = shell.read_with(cx, |shell, cx| {
                let claude = shell.views.get(&own)?.claude.read(cx);
                Some((claude.in_turn(), !claude.drafts(cx).is_empty()))
            });
            match state {
                // the user goes on here: it stays open, as the check below finds
                Ok(Some((_, true))) => break,
                Ok(Some((true, _))) => over = None,
                Ok(Some((false, _))) if over.get_or_insert_with(Instant::now).elapsed() >= TURN_OVER => break,
                Ok(Some((false, _))) => {}
                Ok(None) | Err(_) => return,
            }
        }
        shell
            .update_in(cx, |shell, window, cx| {
                let Some(ix) = shell.workspaces.iter().position(|ws| ws.root == root) else {
                    return;
                };
                let tickets = shell.workspaces[ix].tickets.clone();
                let lines = shell.in_the_way_of_close(&tickets, Some(&own), cx);
                if lines.is_empty() {
                    shell.close_workspace(ix, window, cx);
                } else {
                    tandom_core::log::warn(&format!("{} stays open: {}", root.display(), lines.join("; ")));
                    let note = Notification::info(format!("Closing it would stop or lose this:\n{}", lines.join("\n")))
                        .title(format!("{} stays open", shell.workspaces[ix].name));
                    window.push_notification(note.closes_after(LONG), cx);
                }
            })
            .ok();
    })
    .detach();
}

fn worktree_open(shell: &WeakEntity<Shell>, args: &Value, dir: &Path, cx: &mut AsyncWindowContext) -> Reply {
    shell
        .update_in(cx, |shell, window, cx| {
            let ticket = shell.worktree_arg(args, dir)?;
            shell.activate(ticket.dir.clone(), window, cx);
            shell.chats_aside(dir, cx);
            Ok(ToolReply::text(format!("The user sees {} ({}) now.", ticket.name, ticket.dir.display())))
        })
        .map_err(|_| CLOSED)?
}

async fn worktree_create(shell: &WeakEntity<Shell>, args: &Value, dir: &Path, cx: &mut AsyncWindowContext) -> Reply {
    let key = text_arg(args, "name").ok_or("Say what to call it (name).")?.to_string();
    let ws: Workspace = shell
        .read_with(cx, |shell, _| shell.workspace_arg(args, dir).map(|ix| shell.workspaces[ix].clone()))
        .map_err(|_| CLOSED)??;
    if !ws.has_tickets() {
        return Err(format!("{} is not a git checkout, so it can have no worktrees.", ws.name));
    }
    if !model::is_valid_ticket_key(&key) {
        return Err("name: use letters, digits, '-', '_' and '.', for example LOGIN-42.".into());
    }
    let repos: Vec<String> = ws.tickets.first().map(|main| main.repos.iter().map(|repo| repo.name.clone()).collect()).unwrap_or_default();
    let choices = choices(&repos, args.get("repos").and_then(Value::as_array), text_arg(args, "base"))?;
    let branch = text_arg(args, "branch").map(str::to_string);
    let prompt = text_arg(args, "prompt").map(str::to_string);
    let show = args.get("show").and_then(Value::as_bool).unwrap_or(false);

    let still = format!("{key} is still being made in {}; it opens in Tandom when it is ready. workspace_list shows whether it is there.", ws.name);
    let (send, job) = async_channel::bounded(1);
    let (shell, agent) = (shell.clone(), dir.to_path_buf());
    // on its own: it must open and be set up also when the agent does not wait for it
    cx.spawn(async move |cx| {
        let made = cx.background_executor().spawn(async move {
            let branch = branch.unwrap_or_else(|| config::branch_name(&api::branch_pattern(&ws), &key));
            api::create_ticket(&ws, &key, &branch, &choices).map(|made| (made, branch))
        });
        let reply = match made.await {
            Ok((made, branch)) => open_created(&shell, made, &branch, prompt, show, cx).await,
            Err(error) => Err(error),
        };
        if show && reply.is_ok() {
            shell.update(cx, |shell, cx| shell.chats_aside(&agent, cx)).ok();
        }
        send.send(reply).await.ok();
    })
    .detach();
    answer_of(job, still, cx).await
}

/// Opens the worktree that was just made and says what there is.
async fn open_created(shell: &WeakEntity<Shell>, made: api::CreateResult, branch: &str, prompt: Option<String>, show: bool, cx: &mut AsyncWindowContext) -> Reply {
    let ticket = made.ticket;
    let mut text = format!("Made {} on branch {branch} in {}.", ticket.name, ticket.dir.display());
    for repo in &ticket.repos {
        let what = if repo.kind == api::RepoKind::Worktree { "checked out in" } else { "no checkout of its own, uses" };
        text.push_str(&format!("\n- {}: {what} {}", repo.name, repo.dir.display()));
    }
    for warning in &made.warnings {
        text.push_str(&format!("\nWarning: {warning}"));
    }
    shell.update_in(cx, |shell, window, cx| shell.reload_workspaces(None, window, cx)).map_err(|_| CLOSED)?;
    if !until(shell, cx, |shell| shell.find_ticket(&ticket.dir).is_some()).await {
        text.push_str("\nTandom does not show it yet, and its setup commands did not run.");
        return Ok(ToolReply::text(text));
    }
    let waits = prompt.is_some();
    let tabs = shell.update_in(cx, |shell, window, cx| shell.open_made(&ticket.dir, made.setup, prompt, show, window, cx)).map_err(|_| CLOSED)?;
    if !tabs.is_empty() {
        text.push_str(&format!("\nIts setup runs in its terminal: {}.", tabs.join(", ")));
    }
    if waits {
        text.push_str("\nThe prompt is in the agent's input there; the user sends it.");
    }
    text.push_str(if show { "\nThe user sees it now." } else { "\nIt is open in the background; worktree_open shows it to the user." });
    Ok(ToolReply::text(text))
}

async fn worktree_finish(shell: &WeakEntity<Shell>, args: &Value, dir: &Path, cx: &mut AsyncWindowContext) -> Reply {
    const BY_HAND: &str = "The user can still remove it with Finish in Tandom.";
    let drop_databases = args.get("drop_databases").and_then(Value::as_bool).unwrap_or(false);
    let find = |shell: &mut Shell, cx: &mut Context<Shell>| {
        let ticket = shell.worktree_arg(args, dir)?;
        if ticket.is_main {
            return Err(format!("{} holds the clones themselves and is never finished.", ticket.name));
        }
        if owns(&ticket.dir, dir) {
            return Err(format!("You run in {}: finishing it would stop you. {BY_HAND}", ticket.name));
        }
        let lines = shell.in_the_way(std::slice::from_ref(&ticket), cx);
        if !lines.is_empty() {
            return Err(format!("Not finished, because this would be stopped or lost:\n{}\n{BY_HAND}", lines.join("\n")));
        }
        Ok(ticket)
    };
    let ticket = shell.update(cx, find).map_err(|_| CLOSED)??;

    let still = format!("{} is still being removed. workspace_list shows whether it is gone.", ticket.name);
    let (send, job) = async_channel::bounded(1);
    let shell = shell.clone();
    // on its own: the app must hear of it also when the agent does not wait for it
    cx.spawn(async move |cx| {
        let finished = cx.background_executor().spawn({
            let ticket = ticket.clone();
            async move {
                // more than `finish_ticket` refuses: the dialog shows ignored files, here nobody looks
                let lost: Vec<String> = api::check_before_finish(&ticket)
                    .into_iter()
                    .filter(|problem| matches!(problem.kind, ProblemKind::Uncommitted | ProblemKind::Ignored | ProblemKind::Error))
                    .map(|problem| if problem.repo.is_empty() { problem.message } else { format!("{}: {}", problem.repo, problem.message) })
                    .collect();
                if !lost.is_empty() {
                    return Err(format!("Not finished; nothing was removed:\n{}\n{BY_HAND}", lost.join("\n")));
                }
                api::finish_ticket(&ticket, false, true, drop_databases)
            }
        });
        let reply = match finished.await {
            Ok(result) => {
                shell.update_in(cx, |shell, window, cx| shell.on_finished(&ticket, result.removed, window, cx)).ok();
                if result.removed {
                    // so the next workspace_list does not have it any more
                    until(&shell, cx, |shell| shell.find_ticket(&ticket.dir).is_none()).await;
                }
                let state = if result.removed { "is finished: its folder is gone." } else { "is only partly finished: its folder is still there." };
                Ok(ToolReply::text(format!("{} {state}\n{}", ticket.name, result.messages.join("\n"))))
            }
            Err(error) => Err(error),
        };
        send.send(reply).await.ok();
    })
    .detach();
    answer_of(job, still, cx).await
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::{choices, path_of, pick};

    #[test]
    fn a_workspace_is_named_or_given_by_folder() {
        let items = [("acme", "/p/acme"), ("Shop", "/p/shop"), ("shop", "/other/shop")].map(|(name, dir)| (name.to_string(), PathBuf::from(dir)));
        assert_eq!(pick("workspace", &items, "ACME"), Ok(0));
        assert_eq!(pick("workspace", &items, "/p/shop/"), Ok(1));
        assert!(pick("workspace", &items, "shop").unwrap_err().contains("/other/shop"));
        assert!(pick("workspace", &items, "nope").unwrap_err().contains("acme"));
        assert!(pick("workspace", &items, "/p").is_err());
    }

    #[test]
    fn only_absolute_paths_are_folders() {
        assert_eq!(path_of("/p/acme/"), Some(PathBuf::from("/p/acme")));
        assert!(path_of("~/acme").is_some_and(|path| path.is_absolute() && path.ends_with("acme")));
        assert_eq!(path_of("acme"), None);
        assert_eq!(path_of("../acme"), None);
    }

    #[test]
    fn repos_that_are_not_asked_for_get_no_checkout() {
        let repos = ["backend".to_string(), "frontend".to_string()];
        let made = |asked: Option<serde_json::Value>| {
            choices(&repos, asked.as_ref().and_then(|asked| asked.as_array()), Some("develop"))
                .map(|choices| choices.iter().map(|choice| choice.worktree).collect::<Vec<_>>())
        };
        assert_eq!(made(None), Ok(vec![true, true]));
        assert_eq!(made(Some(json!(["frontend"]))), Ok(vec![false, true]));
        assert!(made(Some(json!(["mobile"]))).unwrap_err().contains("backend, frontend"));
        assert!(made(Some(json!([1]))).is_err());
        assert_eq!(choices(&repos, None, Some("develop")).unwrap()[0].base_branch.as_deref(), Some("develop"));
    }
}
