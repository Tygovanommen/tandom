//! The API the UI codes against. Fixed in step 0 so UI and core agents can work in parallel.
//!
//! Every function marked **STUB** returns sample data or does nothing; the core agents replace the
//! bodies (and may move the code into `model.rs`, `ops.rs`, `claude.rs`, `files.rs`, `state.rs`,
//! re-exporting from here) without changing names, argument types or return types.
//!
//! All functions are blocking. The UI must call them from GPUI's background executor, never from
//! `render` or an event handler directly.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

pub use crate::git::{FileChange, RepoStatus};

// ---------------------------------------------------------------------------------------------
// Workspaces, tickets, repos
// ---------------------------------------------------------------------------------------------

/// A folder with a `.workspace.json`, e.g. `~/PhpstormProjects/acme`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Workspace {
    /// Name from the config, else the folder name.
    pub name: String,
    /// The workspace folder.
    pub root: PathBuf,
    /// True when `main/` is itself the clone (one repo, no sub-folders per repo).
    pub single_repo: bool,
    /// `main` first, then ticket folders sorted by name.
    pub tickets: Vec<Ticket>,
}

/// One folder in a workspace: `main` or a ticket such as `LOGIN-42`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ticket {
    /// Folder name: "main" or the ticket folder.
    pub name: String,
    /// `<workspace>/<name>`. This is the cwd for Claude.
    pub dir: PathBuf,
    /// True for the `main` folder, which holds the real clones and is never finished or deleted.
    pub is_main: bool,
    /// The repos of the workspace, in config order. In a single-repo workspace: one entry whose
    /// `dir` equals the ticket `dir`.
    pub repos: Vec<TicketRepo>,
}

/// One repo inside a ticket folder.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TicketRepo {
    /// Repo name from the config, e.g. "backend".
    pub name: String,
    /// `<ticket>/<repo>` (or the ticket folder itself in a single-repo workspace).
    pub dir: PathBuf,
    pub kind: RepoKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RepoKind {
    /// A real clone (`.git` is a folder). What `main` holds.
    Clone,
    /// A git worktree of the clone in `main` (`.git` is a file).
    Worktree,
    /// A symlink to the checkout in `main`: the repo is visible in the ticket but not branched.
    Attached,
    /// In the config but not on disk in this ticket.
    Missing,
}

/// Finds every workspace directly under `projects_dir` (default `~/PhpstormProjects`).
///
/// **STUB**: returns two sample workspaces rooted at `projects_dir`; nothing is read from disk.
pub fn discover_workspaces(projects_dir: &Path) -> Vec<Workspace> {
    fn ticket(ws: &Path, name: &str, repos: &[(&str, RepoKind)], single: bool) -> Ticket {
        let dir = ws.join(name);
        Ticket {
            name: name.into(),
            is_main: name == "main",
            repos: repos
                .iter()
                .map(|(r, kind)| TicketRepo {
                    name: r.to_string(),
                    dir: if single { dir.clone() } else { dir.join(r) },
                    kind: *kind,
                })
                .collect(),
            dir,
        }
    }
    let acme = projects_dir.join("acme");
    let chat = projects_dir.join("chat");
    vec![
        Workspace {
            name: "acme".into(),
            single_repo: false,
            tickets: vec![
                ticket(&acme, "main", &[("backend", RepoKind::Clone), ("frontend", RepoKind::Clone)], false),
                ticket(&acme, "LOGIN-42", &[("backend", RepoKind::Worktree), ("frontend", RepoKind::Worktree)], false),
                ticket(&acme, "PAY-7", &[("backend", RepoKind::Worktree), ("frontend", RepoKind::Attached)], false),
            ],
            root: acme,
        },
        Workspace {
            name: "chat".into(),
            single_repo: true,
            tickets: vec![
                ticket(&chat, "main", &[("chat", RepoKind::Clone)], true),
                ticket(&chat, "FIX-3", &[("chat", RepoKind::Worktree)], true),
            ],
            root: chat,
        },
    ]
}

/// Branch, ahead/behind and changed files of one checkout. Runs git; takes tens of milliseconds.
/// On failure the result has `error` set instead of panicking.
pub fn repo_status(repo_dir: &Path) -> RepoStatus {
    RepoStatus::read(repo_dir)
}

// ---------------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Names never shown in the file tree.
pub const HIDDEN_NAMES: &[&str] = &[".git", "node_modules", "vendor", ".DS_Store", ".idea"];

/// The entries of one folder (not recursive): folders first, then files, each sorted by name
/// ignoring case. [`HIDDEN_NAMES`] are left out. An unreadable folder gives an empty list.
///
/// Minimal version; the core-claude agent adds `.gitignore` handling in `files.rs`.
pub fn list_dir(path: &Path) -> Vec<FileEntry> {
    let Ok(read) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut out: Vec<FileEntry> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if HIDDEN_NAMES.contains(&name.as_str()) {
                return None;
            }
            let path = e.path();
            // is_dir() follows symlinks, so a linked folder shows as a folder
            Some(FileEntry { name, is_dir: path.is_dir(), path })
        })
        .collect();
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// Files larger than this are not opened in the editor.
pub const MAX_TEXT_BYTES: u64 = 5 * 1024 * 1024;

/// Reads a UTF-8 text file. Errors (as a message for the user) on binary or too-large files.
pub fn read_text(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if meta.len() > MAX_TEXT_BYTES {
        return Err(format!("{} is too large to open ({} MB)", path.display(), meta.len() / 1024 / 1024));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    String::from_utf8(bytes).map_err(|_| format!("{} is not a text file", path.display()))
}

/// Writes a text file, replacing its contents.
pub fn write_text(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("Could not write {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------------------------
// Ticket operations
// ---------------------------------------------------------------------------------------------

/// What to do with one repo when creating a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoChoice {
    /// Repo name from the workspace config.
    pub repo: String,
    /// True: create a worktree on the ticket branch. False: attach (symlink to `main`).
    pub worktree: bool,
    /// Branch to start from; `None` uses the repo's configured or default branch.
    pub base_branch: Option<String>,
}

/// Creates ticket folder `key` in `ws` with a worktree (or attachment) per choice, on `branch`.
/// `key` may contain '/', which becomes '-' in the folder name. Returns the new ticket.
///
/// **STUB**: creates nothing; returns the ticket as it would look.
pub fn create_ticket(ws: &Workspace, key: &str, branch: &str, choices: &[RepoChoice]) -> Result<Ticket, String> {
    let _ = branch;
    let folder = key.replace('/', "-");
    if !crate::model::is_valid_name(&folder) {
        return Err(format!("\"{key}\" is not a valid ticket name"));
    }
    let dir = ws.root.join(&folder);
    Ok(Ticket {
        name: folder,
        is_main: false,
        repos: choices
            .iter()
            .map(|c| TicketRepo {
                name: c.repo.clone(),
                dir: if ws.single_repo { dir.clone() } else { dir.join(&c.repo) },
                kind: if c.worktree { RepoKind::Worktree } else { RepoKind::Attached },
            })
            .collect(),
        dir,
    })
}

/// Something that would be lost, or needs a decision, when a ticket is finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// Repo name; empty when the problem is about the ticket folder itself.
    pub repo: String,
    pub kind: ProblemKind,
    /// A sentence for the user, e.g. "3 changed files are not committed".
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ProblemKind {
    /// Modified, staged or untracked files.
    Uncommitted,
    /// Commits that are on no remote.
    Unpushed,
    /// Files in the ticket folder that belong to no repo.
    Leftover,
    /// The check itself failed (git error).
    Error,
}

/// What finishing `ticket` would lose. Empty means it is safe to finish without `force`.
///
/// **STUB**: returns one sample problem for tickets, none for `main`.
pub fn check_before_finish(ticket: &Ticket) -> Vec<Problem> {
    if ticket.is_main {
        return Vec::new();
    }
    vec![Problem {
        repo: ticket.repos.first().map(|r| r.name.clone()).unwrap_or_default(),
        kind: ProblemKind::Uncommitted,
        message: "2 changed files are not committed".into(),
    }]
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FinishResult {
    /// True when the ticket folder is gone.
    pub removed: bool,
    /// Local branches that were deleted because they were merged.
    pub deleted_branches: Vec<String>,
    /// Things that were kept on purpose, one sentence each (e.g. a folder with leftover files).
    pub kept: Vec<String>,
}

/// Removes the ticket's worktrees and folder. Refuses `main`. With `force` false it fails if
/// [`check_before_finish`] reports problems. `delete_merged` also deletes the ticket branch in
/// each repo where it is fully merged.
///
/// **STUB**: deletes nothing; reports success.
pub fn finish_ticket(ticket: &Ticket, force: bool, delete_merged: bool) -> Result<FinishResult, String> {
    let _ = delete_merged;
    if ticket.is_main {
        return Err("main can not be finished".into());
    }
    if !force && !check_before_finish(ticket).is_empty() {
        return Err("The ticket has work that would be lost".into());
    }
    Ok(FinishResult { removed: true, deleted_branches: Vec::new(), kept: Vec::new() })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalApp {
    Zed,
    PhpStorm,
    Terminal,
}

/// Opens `dir` in another program. Returns once the program is launched.
///
/// **STUB**: does nothing and reports success.
pub fn open_in(app: ExternalApp, dir: &Path) -> Result<(), String> {
    let _ = (app, dir);
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------------------------

/// One step of a Claude turn, parsed from the CLI's stream-json output.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeEvent {
    /// The CLI reported its session id; store it to resume later.
    SessionStarted { session_id: String },
    /// A piece of the answer while it streams. Append to the current message.
    TextDelta(String),
    /// A complete assistant text block. Replaces the deltas received for it.
    Text(String),
    /// Claude calls a tool. `summary` is one line, e.g. the file path or the command.
    ToolUse { name: String, summary: String },
    /// The latest tool call finished.
    ToolResult { ok: bool },
    /// The turn ended. A new prompt can be sent.
    Done { ok: bool, cost_usd: Option<f64> },
    /// The CLI could not be started, crashed, or printed something unreadable.
    Error(String),
}

/// A running Claude Code CLI process for one tab.
///
/// `on_event` is called on a background thread, in order. To reach the UI, send the event over a
/// channel and read it in a task spawned with `cx.spawn` (see docs/GPUI_NOTES.md).
pub struct ClaudeSession {
    on_event: Arc<dyn Fn(ClaudeEvent) + Send + Sync>,
    stopped: Arc<AtomicBool>,
    session_id: String,
}

impl ClaudeSession {
    /// Starts the CLI in `cwd` (the ticket folder) with `--add-dir` for each of `add_dirs`,
    /// and `--resume <id>` when `resume` is given. Emits `SessionStarted` soon after.
    ///
    /// **STUB**: starts no process; emits `SessionStarted` with a sample id.
    pub fn start(
        cwd: &Path,
        add_dirs: &[PathBuf],
        resume: Option<String>,
        on_event: impl Fn(ClaudeEvent) + Send + Sync + 'static,
    ) -> Result<ClaudeSession, String> {
        let _ = (cwd, add_dirs);
        let session_id = resume.unwrap_or_else(|| "sample-session-0001".into());
        on_event(ClaudeEvent::SessionStarted { session_id: session_id.clone() });
        Ok(ClaudeSession { on_event: Arc::new(on_event), stopped: Arc::new(AtomicBool::new(false)), session_id })
    }

    /// Sends a user prompt. Returns at once; the answer arrives through `on_event`, ending with
    /// `Done` or `Error`.
    ///
    /// **STUB**: emits a short sample answer with one tool call, with small delays.
    pub fn send(&self, prompt: &str) -> Result<(), String> {
        self.stopped.store(false, Ordering::SeqCst);
        let on_event = self.on_event.clone();
        let stopped = self.stopped.clone();
        let prompt = prompt.to_string();
        std::thread::spawn(move || {
            let pause = || std::thread::sleep(std::time::Duration::from_millis(120));
            let answer = format!("You asked: \"{prompt}\". This is a sample answer from the stub.");
            let script = [
                ClaudeEvent::TextDelta("Let me look ".into()),
                ClaudeEvent::TextDelta("at the code.".into()),
                ClaudeEvent::Text("Let me look at the code.".into()),
                ClaudeEvent::ToolUse { name: "Read".into(), summary: "backend/composer.json".into() },
                ClaudeEvent::ToolResult { ok: true },
                ClaudeEvent::Text(answer),
            ];
            for event in script {
                if stopped.load(Ordering::SeqCst) {
                    on_event(ClaudeEvent::Done { ok: false, cost_usd: None });
                    return;
                }
                pause();
                on_event(event);
            }
            on_event(ClaudeEvent::Done { ok: true, cost_usd: Some(0.0123) });
        });
        Ok(())
    }

    /// Interrupts the current turn (a `Done { ok: false, .. }` follows) or does nothing when idle.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    /// The session id reported by the CLI, for `resume` next time.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

// ---------------------------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------------------------

/// What the app remembers between runs. Stored as JSON in the OS config folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppState {
    /// Where workspaces are looked for.
    pub projects_dir: PathBuf,
    /// Ticket folders (`Ticket::dir`) of the open tabs, in tab order.
    pub open_tabs: Vec<PathBuf>,
    /// Index into `open_tabs`.
    pub active_tab: Option<usize>,
    /// Claude session id per ticket folder (the path as a string).
    pub sessions: BTreeMap<String, String>,
}

impl Default for AppState {
    fn default() -> Self {
        AppState {
            projects_dir: dirs::home_dir().unwrap_or_default().join("PhpstormProjects"),
            open_tabs: Vec::new(),
            active_tab: None,
            sessions: BTreeMap::new(),
        }
    }
}

impl AppState {
    /// `<config dir>/workspaces-app/state.json`.
    pub fn file() -> PathBuf {
        dirs::config_dir().unwrap_or_default().join("workspaces-app").join("state.json")
    }

    /// Loads the state; a missing or unreadable file gives the default.
    ///
    /// **STUB**: always returns the default.
    pub fn load() -> AppState {
        AppState::default()
    }

    /// Saves the state.
    ///
    /// **STUB**: writes nothing.
    pub fn save(&self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_dir_sorts_and_hides() {
        let dir = tempfile::tempdir().unwrap();
        for d in ["src", ".git", "node_modules", "Zed"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        for f in ["b.txt", "A.txt", ".env"] {
            std::fs::write(dir.path().join(f), "x").unwrap();
        }
        let names: Vec<_> = list_dir(dir.path()).into_iter().map(|e| (e.name, e.is_dir)).collect();
        let expected = [("src", true), ("Zed", true), (".env", false), ("A.txt", false), ("b.txt", false)];
        assert_eq!(names, expected.map(|(n, d)| (n.to_string(), d)));
        assert!(list_dir(&dir.path().join("nope")).is_empty());
    }

    #[test]
    fn text_round_trip_and_binary_refused() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.txt");
        write_text(&f, "héllo\n").unwrap();
        assert_eq!(read_text(&f).unwrap(), "héllo\n");
        std::fs::write(&f, [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_text(&f).is_err());
    }

    #[test]
    fn stub_shapes() {
        let ws = discover_workspaces(Path::new("/p"));
        assert!(ws[0].tickets[0].is_main);
        assert!(ws[1].single_repo && ws[1].tickets[1].repos[0].dir == ws[1].tickets[1].dir);
        let choice = RepoChoice { repo: "backend".into(), worktree: true, base_branch: None };
        let t = create_ticket(&ws[0], "LOGIN-9/form", "feature/LOGIN-9/form", &[choice]).unwrap();
        assert_eq!(t.name, "LOGIN-9-form");
        assert!(finish_ticket(&ws[0].tickets[0], true, false).is_err());
        assert!(finish_ticket(&t, false, false).is_err());
        assert!(finish_ticket(&t, true, false).unwrap().removed);
    }

    #[test]
    fn stub_claude_session_streams_to_done() {
        let (tx, rx) = std::sync::mpsc::channel();
        let s = ClaudeSession::start(Path::new("/p"), &[], None, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        s.send("hi").unwrap();
        let mut events = Vec::new();
        loop {
            let e = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            let done = matches!(e, ClaudeEvent::Done { .. });
            events.push(e);
            if done {
                break;
            }
        }
        assert!(matches!(events[0], ClaudeEvent::SessionStarted { .. }));
        assert_eq!(events.last(), Some(&ClaudeEvent::Done { ok: true, cost_usd: Some(0.0123) }));
    }
}
