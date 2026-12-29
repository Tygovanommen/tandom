//! The API the UI codes against: `tandom_core::api`. Everything here is real; the work is done in the
//! other modules of this crate. Their types are re-exported here; this file holds the thin entry
//! points.
//!
//! - **Workspaces**: [`discover_workspaces`], [`load_workspace`], [`load_folder`], [`repo_status`];
//!   types [`Workspace`], [`Ticket`], [`TicketRepo`], [`RepoKind`], [`RepoStatus`], [`FileChange`].
//! - **Files**: [`list_dir`], [`read_text`], [`write_text`], [`changed_on_disk`], [`save_recovered`],
//!   [`language_for`], [`create_file`], [`create_dir`], [`paste_into`], [`delete_path`];
//!   [`FileEntry`].
//! - **Tickets**: [`create_ticket`] ([`RepoChoice`], [`CreateResult`]), [`check_before_finish`]
//!   ([`Problem`], [`ProblemKind`]), [`finish_ticket`] ([`FinishResult`]).
//! - **New workspace**: [`create_workspace_with_progress`], [`add_repos`]
//!   ([`NewRepo`], [`CreateWorkspaceResult`]), [`edit_workspace`] ([`EditWorkspaceResult`]),
//!   [`repo_sources`], [`parse_repo_source`] ([`RepoSource`]),
//!   [`check_adoptable`], [`suggest_names`] ([`SuggestedNames`]).
//! - **Clone repository** (GitHub, GitLab, any URL): [`forge_account`] ([`Forge`], [`Account`],
//!   [`Protocol`]), [`forge_repos`] ([`RemoteRepo`]), [`filter_remote_repos`], [`test_clone_url`]
//!   ([`RemoteInfo`]).
//! - **Git menu**: [`git_fetch`], [`git_pull`], [`git_push`], [`git_commit_partial`], [`git_branches`],
//!   [`git_create_branch`], [`git_switch_branch`] ([`GitError`], [`GitErrorKind`], [`BranchList`]).
//! - **Git workflow** (branches popup, Update Project, diff, Commit tool window):
//!   [`git_branch_overview`], [`git_create_branch_from`], [`git_delete_branch`], [`git_merge`],
//!   [`git_rebase_onto`], [`git_update`] ([`UpdateMethod`], [`GitPrefs`]), [`git_outgoing`],
//!   [`git_compare_with`], [`git_last_commit_message`], [`generate_commit_message`]
//!   ([`CommitChanges`]), [`git_file_text`], [`git_file_diff_renamed`] ([`Version`]), [`git_rollback`],
//!   [`diff_versions`] ([`FileDiff`]).
//! - **Merge conflicts**: [`git_in_progress`] ([`InProgress`], [`ConflictFile`]),
//!   [`git_conflict_versions`], [`git_accept_side`], [`git_resolve_file`],
//!   [`git_finish_operation`], [`git_abort_operation`]; the merge window's [`Merge`].
//! - **Notifications**: [`notify_native`].
//! - **Claude and Codex**: [`ClaudeSession`] (`start`, `send`, `stop`, `set_model`, `model`,
//!   `set_effort`, `effort`, `set_permission_mode`, `permission_mode`, `session_id`) runs the
//!   CLI of the [`Provider`] in [`ClaudeOptions::provider`]; [`ClaudeOptions`],
//!   [`ClaudeEvent`] ([`RateWindow`]), [`Attachment`], [`attachment_from_path`], [`models_for`]
//!   ([`ModelChoice`], [`claude_models`]), [`efforts_for`] ([`EffortChoice`],
//!   [`claude_efforts`]), [`permission_modes_for`] ([`PermissionChoice`],
//!   [`claude_permission_modes`], [`codex_permission_modes`], [`is_full_access`]),
//!   [`api_key_in_env`], [`list_past_sessions`] ([`PastSession`]), [`load_past_transcript`]
//!   ([`TranscriptItem`]).
//! - **Sound**: [`play_sound`] ([`Sound`]), [`sound_choices`], [`sound_in_use`].
//! - **Updates**: in [`crate::update`] (`check`, `download`, `install`, `relaunch_after_exit`).
//! - **App state**: [`AppState`] (`file`, `load`, `save`), [`SessionInfo`], [`UiSettings`].
//!
//! All functions are blocking (git, disk, starting programs). The UI must call them from GPUI's
//! background executor, never from `render` or an event handler directly. The exceptions, which
//! return at once: [`ClaudeSession::send`], [`ClaudeSession::stop`], [`ClaudeSession::set_model`],
//! [`ClaudeSession::model`], [`ClaudeSession::set_effort`], [`ClaudeSession::effort`],
//! [`ClaudeSession::set_permission_mode`], [`ClaudeSession::permission_mode`],
//! [`ClaudeSession::session_id`], [`claude_models`], [`claude_efforts`],
//! [`claude_permission_modes`], [`codex_permission_modes`], [`efforts_for`],
//! [`permission_modes_for`], [`language_for`]. ([`models_for`] reads a small file for Codex.)
//!
//! Errors are `String`s written for the user; show them as they are. Nothing here panics.

use std::path::{Path, PathBuf};

pub use crate::files::{FileEntry, ImageInfo, HIDDEN_NAMES, IMAGE_EXTENSIONS, MAX_IMAGE_DIFF_BYTES, MAX_TEXT_BYTES};
pub use crate::git::{FileChange, RepoStatus};
pub use crate::model::{RepoKind, Ticket, TicketRepo, Workspace};
pub use crate::ops::{apply_links, check_branch_pattern, check_copy_entry, FinishResult, Isolation, Problem, ProblemKind, RepoChoice, SetupRun};
pub use crate::state::{AppState, ClaudeConnection, ClaudeSettings, McpServerConfig, ProviderDefaults, SessionInfo, UiSettings};

// ---------------------------------------------------------------------------------------------
// Workspaces, tickets, repos
// ---------------------------------------------------------------------------------------------

/// Finds every workspace (a folder with a `.workspace.json`) directly under `projects_dir`,
/// sorted by name ignoring case. Only looks at the file system, no git commands, so it is fast
/// enough to run on every refresh. An unreadable folder gives an empty list.
pub fn discover_workspaces(projects_dir: &Path) -> Vec<Workspace> {
    crate::model::discover_workspaces(projects_dir)
}

/// The workspace in folder `root` as it is on disk now, or `None` when it has no
/// `.workspace.json`. Use it to refresh one workspace after creating or finishing a ticket.
pub fn load_workspace(root: &Path) -> Option<Workspace> {
    crate::model::load_workspace(root)
}

/// A folder the user opened with "Open folder…": the workspace when it has a `.workspace.json`
/// (also outside the projects folder), else a plain-folder workspace ([`Workspace::folder`]).
/// `None` when `dir` is not a folder. Only looks at the file system.
pub fn load_folder(dir: &Path) -> Option<Workspace> {
    crate::model::load_folder(dir)
}

/// The lines each of `files` gained and lost since the last commit, by path; a new file gained
/// all of its lines. Pictures and other binary files are left out.
pub fn changed_lines(repo_dir: &Path, files: &[FileChange]) -> std::collections::HashMap<String, (u32, u32)> {
    crate::git::changed_lines(repo_dir, files)
}

/// Branch, ahead/behind and changed files of one checkout. Runs git; takes tens of milliseconds.
/// On failure the result has `error` set instead of panicking.
pub fn repo_status(repo_dir: &Path) -> RepoStatus {
    RepoStatus::read(repo_dir)
}

// ---------------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------------

/// The entries of one folder (not recursive): folders first, then files, each sorted by name
/// ignoring case. [`HIDDEN_NAMES`] are left out; `.gitignore` is not looked at. A link to a
/// folder counts as a folder. An unreadable folder gives an empty list.
pub fn list_dir(path: &Path) -> Vec<FileEntry> {
    crate::files::list_dir(path)
}

/// Which of `paths` (relative to `dir`) are ignored by git (`.gitignore`, `info/exclude`, the
/// global excludes); inside an ignored folder counts too, tracked files never do. Runs git;
/// empty outside a checkout.
pub fn git_ignored(dir: &Path, paths: &[String]) -> std::collections::HashSet<String> {
    crate::git::ignored(dir, paths)
}

/// Reads a UTF-8 text file. Errors (as a message for the user) on folders, binary files and
/// files over [`MAX_TEXT_BYTES`].
pub fn read_text(path: &Path) -> Result<String, String> {
    crate::files::read_text(path)
}

/// True when `path` is a picture the editor shows as an image (by its extension).
pub fn is_image(path: &Path) -> bool {
    crate::files::is_image(path)
}

/// True when `path` is a video the editor plays (by its extension).
pub fn is_video(path: &Path) -> bool {
    crate::files::is_video(path)
}

/// The bytes of `path` (relative to `repo`) in `version`, for a picture: no text checks.
/// `Ok(None)` when it does not exist there. Files over `max_bytes` are an error.
pub fn git_file_bytes(repo: &Path, path: &str, version: &Version, max_bytes: u64) -> Result<Option<Vec<u8>>, GitError> {
    crate::gitops::file_bytes(repo, path, version, max_bytes)
}

/// Size and pixel dimensions of image data held in memory (a `git` version of a file).
pub fn image_info_from_bytes(bytes: &[u8]) -> ImageInfo {
    crate::files::image_info_from_bytes(bytes)
}

/// Size on disk and pixel dimensions of an image file. Errors (as a message for the user) when
/// the file can not be read.
pub fn image_info(path: &Path) -> Result<ImageInfo, String> {
    crate::files::image_info(path)
}

/// Writes a text file, replacing its contents in one step (a crash never leaves half a file).
/// Permissions are kept; a link keeps pointing at the rewritten file.
pub fn write_text(path: &Path, text: &str) -> Result<(), String> {
    crate::files::write_text(path, text)
}

/// [`write_text`] for an edit the user made, so it is not taken for an agent's ([`crate::own_writes`]).
pub fn save_edit(path: &Path, text: &str) -> Result<(), String> {
    write_text(path, text)?;
    crate::own_writes::saved(path, text);
    Ok(())
}

/// True when the file no longer holds `expected` (the text last read from or written to it):
/// another program changed it meanwhile. False when it is unchanged or gone. Check this before
/// [`write_text`] replaces a file with an editor's text.
pub fn changed_on_disk(path: &Path, expected: &str) -> bool {
    crate::files::changed_on_disk(path, expected)
}

/// Saves the unsaved editor texts of a ticket folder that is gone from disk, so they are not lost
/// with its tabs: one file per text in a new folder under `<OS config dir>/tandom/recovered/`.
/// `label` is the ticket's name, `files` the original path and text of each tab. Returns the folder.
pub fn save_recovered(label: &str, files: &[(PathBuf, String)]) -> Result<PathBuf, String> {
    crate::files::save_recovered_in(&AppState::file().with_file_name("recovered"), label, files)
}

// Local history: earlier texts of edited files, kept under `<OS config dir>/tandom/local-history/`.
// See `crate::local_history`.
pub use crate::local_history::{Origin as HistoryOrigin, Revision as HistoryRevision};

fn history_dir() -> PathBuf {
    AppState::file().with_file_name("local-history")
}

/// Keeps `after` in the local history of `path`, and `before` (the text it had until now) when
/// the history does not end with it. Never fails; see [`crate::local_history::record_in`].
pub fn history_record(path: &Path, before: Option<&str>, after: &str, origin: HistoryOrigin) {
    crate::local_history::record_in(&history_dir(), path, before, after, origin, crate::local_history::now_ms());
}

/// The local history of `path`, newest first.
pub fn history_revisions(path: &Path) -> Vec<HistoryRevision> {
    crate::local_history::revisions_in(&history_dir(), path)
}

/// Puts the text of `revision` back in `path`. What the file holds now is kept in the history
/// first, so a revert can itself be reverted.
pub fn history_revert(path: &Path, revision: &HistoryRevision) -> Result<(), String> {
    let text = revision.text()?;
    let before = read_text(path).ok();
    save_edit(path, &text)?;
    history_record(path, before.as_deref(), &text, HistoryOrigin::Reverted);
    Ok(())
}

/// Now, in milliseconds since 1970 (the unit of a revision's time).
pub fn history_now() -> u64 {
    crate::local_history::now_ms()
}

/// A moment (milliseconds since 1970) as `2026-12-18 19:33:42` in local time.
pub fn local_time(time_ms: u64) -> String {
    crate::log::timestamp(std::time::UNIX_EPOCH + std::time::Duration::from_millis(time_ms))
}

/// A moment on the user's calendar and clock, see [`local_moment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalMoment {
    /// Days since 1 January 1970 (a Thursday): two moments of one calendar day have the same.
    pub day: i64,
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    /// Day of the month, from 1.
    pub date: u32,
    pub hour: u32,
    pub minute: u32,
}

/// A moment (seconds since 1970) in local time.
pub fn local_moment(unix: u64) -> LocalMoment {
    crate::log::local_moment(unix)
}

/// Removes local history older than a week. For the start of the app.
pub fn history_prune() {
    crate::local_history::prune_in(&history_dir(), crate::local_history::now_ms());
}

/// Writes an editor tab's text to its file and keeps it in the local history. `expected` is the
/// text the tab last read or wrote: `Ok(false)` when the file no longer holds it (another program
/// changed it) and `overwrite` is not set; nothing is written then.
pub fn save_text(path: &Path, expected: &str, text: &str, overwrite: bool) -> Result<bool, String> {
    let changed = changed_on_disk(path, expected);
    if changed && !overwrite {
        return Ok(false);
    }
    // What an overwrite replaces is not `expected`: keep what is really there.
    let before = if changed { read_text(path).ok() } else { Some(expected.to_string()) };
    save_edit(path, text)?;
    history_record(path, before.as_deref(), text, HistoryOrigin::Saved);
    Ok(true)
}

/// Makes an empty file `name` in `dir` and returns its path. `name` may hold folders
/// ("Http/Kernel.php"), which are made too; it can not leave `dir`. Errors when it exists.
pub fn create_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    crate::files::create_file(dir, name).inspect(|path| crate::own_writes::saved(path, ""))
}

/// Makes the folder `name` (and the folders above it) in `dir`. Errors when it exists.
pub fn create_dir(dir: &Path, name: &str) -> Result<PathBuf, String> {
    crate::files::create_dir(dir, name)
}

/// Copies files and folders into `dir` (APFS clones on macOS); a taken name gets a Finder-style
/// "name copy.ext". Returns the new paths.
pub fn paste_into(dir: &Path, sources: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    crate::files::paste_into(dir, sources).inspect(|made| made.iter().for_each(|path| crate::own_writes::pasted(path)))
}

/// Moves files and folders into `dir`; a taken name stops all of it, nothing is replaced. Returns
/// what was moved (from, to) and what went wrong.
pub fn move_into(dir: &Path, sources: &[PathBuf]) -> (Vec<(PathBuf, PathBuf)>, Option<String>) {
    let (moves, error) = crate::files::move_into(dir, sources);
    for (from, to) in &moves {
        crate::own_writes::deleted(from);
        crate::own_writes::pasted(to);
    }
    (moves, error)
}

/// Deletes a file or folder for good. A link is removed, never what it points to.
pub fn delete_path(path: &Path) -> Result<(), String> {
    crate::copy::delete_recursively(path).inspect(|_| crate::own_writes::deleted(path))
}

/// The language id for syntax highlighting, by file name: "php", "javascript", "typescript",
/// "tsx", "json", "markdown", "css", "html" (also Vue and Blade), else "text".
pub fn language_for(path: &Path) -> &'static str {
    crate::files::language_for(path)
}

// ---------------------------------------------------------------------------------------------
// Ticket operations
// ---------------------------------------------------------------------------------------------

/// A ticket that was created, and what went wrong on the way.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateResult {
    /// The new ticket as it is on disk.
    pub ticket: Ticket,
    /// One sentence each, to show to the user: a repo whose worktree could not be created while
    /// another one worked, a fetch that failed (the local state was used), a file that could not
    /// be copied from `main`, a link that could not be made. Empty when all went well.
    pub warnings: Vec<String>,
    /// The repos' setup commands (`setup` in `.workspace.json`), for the UI to run in the new
    /// worktrees' terminals. Creating does not run them.
    pub setup: Vec<SetupRun>,
}

/// Creates ticket folder `key` in `ws` with a worktree on `branch` for every choice that has
/// `worktree` set, copies the configured files (`.env`, `vendor`, ...) from `main`, makes the
/// Herd links and saves the branch in `.workspace.json`. `key` may contain '/', which becomes
/// '-' in the folder name. Fetches from the remote, so it can take a while.
///
/// - `Err`: nothing was created (invalid name or branch, the folder already exists, no repo
///   chosen, or no worktree at all could be made). The message says why.
/// - `Ok`: the ticket exists with at least one worktree. Check `warnings`: a repo that failed
///   is reported there and shows as [`RepoKind::Attached`] in `ticket.repos`.
pub fn create_ticket(
    ws: &Workspace,
    key: &str,
    branch: &str,
    choices: &[RepoChoice],
) -> Result<CreateResult, String> {
    create_ticket_reporting(ws, key, branch, choices, &mut |_| {})
}

/// [`create_ticket`], saying what it is doing while it does it ("backend: fetching origin/main",
/// "backend: creating worktree on feature/LOGIN-42"). The fetches make this take seconds to
/// minutes, so a dialog that shows these lines is the difference between "it is working" and
/// "it is stuck".
///
/// `on_step` is called on the thread doing the work, before the step it names is done, so it
/// must return at once: pass the line to the UI, never wait for it.
pub fn create_ticket_reporting(
    ws: &Workspace,
    key: &str,
    branch: &str,
    choices: &[RepoChoice],
    on_step: &mut dyn FnMut(&str),
) -> Result<CreateResult, String> {
    // a plain folder that is a checkout gets its tickets in a workspace of its own (one that is
    // no checkout is refused there)
    let mut log = crate::ops::ReportLog::new(on_step);
    let ticket = crate::ops::create_ticket_logged(ws, key, branch, choices, &mut log)?;
    let setup = crate::ops::setup_runs(&ws.tickets_root, &ticket);
    Ok(CreateResult { ticket, warnings: log.warnings, setup })
}

pub use crate::ticket_check::{check_ticket, ticket_checkout, RepoCheck, RepoOutcome, TicketCheck};

/// What finishing `ticket` would lose or leave behind, read from disk and git now. Empty means
/// it can be finished without `force` and its folder will be removed. `main` gives an empty
/// list (it can never be finished). A ticket that may not be finished at all gives one
/// [`ProblemKind::Error`] saying why.
///
/// Only [`ProblemKind::Uncommitted`] and [`ProblemKind::Error`] on a repo make
/// [`finish_ticket`] refuse without `force`. `Unpushed` commits stay on their branch in `main`,
/// and `Leftover` files make the folder stay; both are worth a warning, not a refusal, as are
/// `Ignored` files, which are deleted with the worktree.
/// Changes shelved in PhpStorm (`.idea/shelf`) count as `Uncommitted` in a worktree and as a
/// `Leftover` in the ticket folder. Commits on a detached HEAD that are on no branch are an
/// `Error`: they would be lost, so [`finish_ticket`] refuses them with `force` too.
pub fn check_before_finish(ticket: &Ticket) -> Vec<Problem> {
    crate::ops::check_before_finish(ticket)
}

/// Removes the ticket's worktrees (`git worktree remove`), their links and then its folder.
/// With `force`, uncommitted work in the worktrees is discarded. `delete_merged` also deletes
/// the ticket branch in each repo where it is fully merged.
///
/// - `Err`: refused, **nothing was removed**. Either the folder may never be finished (`main`,
///   a link, anything that is not a ticket folder of a workspace), or `force` is off and a
///   worktree has uncommitted changes or could not be read, or (also with `force`) a worktree
///   has commits on a detached HEAD that are on no branch. The message says which; show it.
/// - `Ok` with `removed` true: the ticket is gone. `kept` may still name a branch that was not
///   merged or a link that could not be removed.
/// - `Ok` with `removed` false: partly done. Some worktrees may be gone; `kept` says what is
///   still there and why (a worktree git refused to remove, or the folder holds files that
///   belong to no repo, which are never deleted). Reload the workspace and show `kept`.
///
/// Commits that are not pushed do not stop a finish: they stay on their branch in the clone in
/// `main`. Ask the user first, based on [`check_before_finish`].
pub fn finish_ticket(ticket: &Ticket, force: bool, delete_merged: bool, drop_databases: bool) -> Result<FinishResult, String> {
    crate::ops::finish_ticket(ticket, force, delete_merged, drop_databases)
}

// ---------------------------------------------------------------------------------------------
// New workspace, add repo
// ---------------------------------------------------------------------------------------------

pub use crate::workspace_ops::{expand_tilde, NewRepo, RepoSource, SuggestedNames};
pub use crate::model::{check_repo_name, check_workspace_name};
pub use crate::todos::{is_todo_tool, Todo, TodoList, TodoStatus, TodoStep};
pub use crate::claude::{read_catalog, tool_detail};
pub use crate::claude_models::{
    claude_model_families, claude_models, default_claude_model, restore as restore_claude_models,
};
pub use crate::skills::{AgentEntry, Catalog};
pub use crate::skills::{claude_skills_dir, delete_skill, is_command_name, list_skills, slash_commands, write_new_skill, SkillEntry, SlashCommand};

/// A workspace that was created (or got repos added), and what went wrong on the way.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateWorkspaceResult {
    /// The workspace as it is on disk now; `tickets[0]` is its `main`.
    pub workspace: Workspace,
    /// One sentence each: a link that could not be made, a `git worktree repair` that failed.
    /// Empty when all went well.
    pub warnings: Vec<String>,
}

/// Creates workspace `name` in `projects_dir` (the folder `projects_dir/name` with `main/` and a
/// `.workspace.json`) and clones or adopts `repos` into it. One repo goes in `main/` itself
/// (single-repo workspace); with more, each gets `main/<name>`. No repos gives an empty `main/`.
/// Clones (timeout 10 minutes per repo), so it can take a while. `progress` is told what it is
/// doing ("Cloning git@…", "Moving shop to main/backend"), on the calling thread.
///
/// - `Err`: refused or failed; **what this call made is undone** (clones deleted, adopted
///   folders moved back, links and folders it made removed) and nothing that was there before
///   is deleted. Refused: an invalid name, a workspace or a non-empty folder of that name, two
///   repos with one name, an adopted folder that is a link, a worktree, not a git checkout, or
///   part of another workspace. The message says why (and what could not be undone, if any).
/// - `Ok`: the workspace exists with every repo; show `warnings`.
///
/// Adopting moves the folder (a checkout called like the workspace is first renamed aside),
/// runs `git worktree repair` so its worktrees keep working, and saves its old path as
/// `adoptedFrom`, like the PhpStorm plugin.
pub fn create_workspace_with_progress(
    projects_dir: &Path,
    name: &str,
    repos: &[NewRepo],
    progress: &mut dyn FnMut(&str),
) -> Result<CreateWorkspaceResult, String> {
    let mut log = ProgressLog { progress, warnings: Vec::new() };
    let root = crate::workspace_ops::create_workspace_logged(projects_dir, name, repos, &mut log)?;
    let workspace = load_workspace(&root).ok_or_else(|| format!("{} was created but can not be read", root.display()))?;
    Ok(CreateWorkspaceResult { workspace, warnings: log.warnings })
}

/// Clones or adopts `repos` into `main/<name>` of an existing workspace, like
/// [`create_workspace_with_progress`] does (same checks, all or nothing). Refused for a single-repo workspace
/// (its one repo is `main/` itself) and for a name the workspace already has.
pub fn add_repos(ws: &Workspace, repos: &[NewRepo], progress: &mut dyn FnMut(&str)) -> Result<CreateWorkspaceResult, String> {
    if ws.folder {
        return Err(format!("{} is a folder, not a workspace: it can not take repos.", ws.name));
    }
    let mut log = ProgressLog { progress, warnings: Vec::new() };
    crate::workspace_ops::add_repos_logged(&ws.root, repos, &mut log)?;
    let workspace = load_workspace(&ws.root).ok_or_else(|| format!("{} can not be read", ws.root.display()))?;
    Ok(CreateWorkspaceResult { workspace, warnings: log.warnings })
}

/// What [`edit_workspace`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct EditWorkspaceResult {
    /// The workspace as it is on disk now.
    pub workspace: Workspace,
    /// For the user, one sentence each: where a removed repo's clone was moved to.
    pub notes: Vec<String>,
    /// Things that went wrong after something had changed, one sentence each.
    pub warnings: Vec<String>,
}

/// Removes the repos named in `remove` from `ws` and adds `add`; see
/// [`crate::workspace_ops::edit_workspace_logged`]. A removed repo's worktrees in the tickets are
/// removed and its clone is moved out of the workspace (never deleted); refused, with nothing
/// changed, when a worktree has uncommitted or shelved changes or commits on no branch. Adding
/// to a single-repo workspace moves `main/` to `main/<repo>` first (refused while it has tickets
/// with a checkout).
///
/// `Err`: nothing was changed. Once something changed, later failures are `warnings` in `Ok`.
pub fn edit_workspace(
    ws: &Workspace,
    remove: &[String],
    add: &[NewRepo],
    progress: &mut dyn FnMut(&str),
) -> Result<EditWorkspaceResult, String> {
    if ws.folder {
        return Err(format!("{} is a folder, not a workspace: it has no repos to manage.", ws.name));
    }
    let mut log = ProgressLog { progress, warnings: Vec::new() };
    let notes = crate::workspace_ops::edit_workspace_logged(&ws.root, remove, add, &mut log)?;
    let workspace = load_workspace(&ws.root).ok_or_else(|| format!("{} can not be read", ws.root.display()))?;
    Ok(EditWorkspaceResult { workspace, notes, warnings: log.warnings })
}

/// Saves the workspace's issue tracker link (`issueUrl`, see [`issue_link`]); empty removes it.
/// Errors when it is not a web address, or the config can not be written.
pub fn set_issue_url(root: &Path, url: &str) -> Result<(), String> {
    let url = url.trim();
    if !url.is_empty() && !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("The tracker link must start with https://.".into());
    }
    let value = (!url.is_empty()).then(|| url.to_string());
    crate::config::update(&root.join(crate::config::FILE_NAME), |cfg| {
        let changed = cfg.issue_url != value;
        cfg.issue_url = value;
        changed
    })
    .map(|_| ())
}

/// Remembers the title of the issue that ticket folder `ticket` of `ws` was made for: its pull
/// requests start with it.
pub fn save_issue_title(ws: &Workspace, ticket: &str, title: &str) -> Result<(), String> {
    crate::config::update(&ws.tickets_root.join(crate::config::FILE_NAME), |cfg| {
        cfg.set_ticket_title(ticket, title);
        true
    })
    .map(|_| ())
}

/// The title [`save_issue_title`] saved. `root`: the workspace's `tickets_root`. Reads the file.
pub fn saved_issue_title(root: &Path, ticket: &str) -> Option<String> {
    crate::config::WorkspaceConfig::load(&root.join(crate::config::FILE_NAME)).ok()?.ticket_title(ticket)
}

/// The setup command of each repo of `ws` (`setup` in `.workspace.json`), as (repo, command) in
/// the order of its main folder; an empty string when a repo has none. Reads the file.
pub fn setup_commands(ws: &Workspace) -> Vec<(String, String)> {
    crate::ops::setup_commands(&ws.tickets_root, &main_repos(ws))
}

pub(crate) fn main_repos(ws: &Workspace) -> Vec<String> {
    ws.tickets.iter().find(|t| t.is_main).map(|main| main.repos.iter().map(|r| r.name.clone()).collect()).unwrap_or_default()
}

/// What new worktrees of each repo of `ws` get copied from main (`copy` in `.workspace.json`),
/// as (repo, entries) in the order of its main folder. Reads the file.
pub fn copy_lists(ws: &Workspace) -> Vec<(String, Vec<String>)> {
    crate::ops::copy_lists(&ws.tickets_root, &main_repos(ws))
}

/// Saves copy lists of `ws` as (repo, entries); errors as [`set_setup_commands`], and for an
/// entry that leads out of the repo ([`check_copy_entry`]).
pub fn set_copy_lists(ws: &Workspace, lists: &[(String, Vec<String>)]) -> Result<(), String> {
    if ws.folder {
        crate::ops::prepare_folder_tickets_root(ws)?;
    }
    crate::ops::set_copy_lists(&ws.tickets_root, lists)
}

/// The branch a new worktree of `ws` gets, with `{ticket}` for its name. Reads the file.
pub fn branch_pattern(ws: &Workspace) -> String {
    crate::ops::branch_pattern(&ws.tickets_root)
}

/// Saves the [`branch_pattern`]; empty goes back to `feature/{ticket}`. Errors as
/// [`set_setup_commands`], and when it has no `{ticket}` or git allows no such branch.
pub fn set_branch_pattern(ws: &Workspace, pattern: &str) -> Result<(), String> {
    if ws.folder {
        crate::ops::prepare_folder_tickets_root(ws)?;
    }
    crate::ops::set_branch_pattern(&ws.tickets_root, pattern)
}

/// Saves setup commands of `ws` as (repo, command), run in each new worktree of that repo; an
/// empty command removes it. A plain folder gets the workspace that holds its worktrees first
/// (it is made by its first worktree otherwise). Errors when `.workspace.json` can not be read
/// or written, or the folder is no git checkout (it has no worktrees to set up).
pub fn set_setup_commands(ws: &Workspace, commands: &[(String, String)]) -> Result<(), String> {
    if ws.folder {
        crate::ops::prepare_folder_tickets_root(ws)?;
    }
    crate::ops::set_setup_commands(&ws.tickets_root, commands)
}

/// *blocking*. Saves what new worktrees of repos of `ws` get for themselves; errors as
/// [`set_setup_commands`], and for a setting or a name that can not be.
pub fn set_isolation(ws: &Workspace, changes: &[(String, Isolation)]) -> Result<(), String> {
    if ws.folder {
        crate::ops::prepare_folder_tickets_root(ws)?;
    }
    crate::ops::set_isolation(&ws.tickets_root, changes, &main_repos(ws))
}

pub use crate::isolate::{check_database_name, check_setting, finish_plan, preview, try_database, FinishPlan};
pub use crate::isolate_suggest::{plans, DatabasePlan, Plans, RepoPlan, Setting};

/// The command that tests repo `repo` of `ws`, checked out at `dir`, and whether it was saved
/// (`check` in `.workspace.json`) instead of guessed from its files. `None`: nothing to run.
pub fn check_command(ws: &Workspace, repo: &str, dir: &Path) -> Option<(String, bool)> {
    match crate::ops::check_command(&ws.tickets_root, repo) {
        Some(command) => Some((command, true)),
        None => crate::checks::detect(dir).map(|command| (command, false)),
    }
}

/// Saves the command that tests `repo`; empty goes back to the guess. Errors as
/// [`set_setup_commands`].
pub fn set_check_command(ws: &Workspace, repo: &str, command: &str) -> Result<(), String> {
    if ws.folder {
        crate::ops::prepare_folder_tickets_root(ws)?;
    }
    crate::ops::set_check_command(&ws.tickets_root, repo, command)
}

/// Where each repo of `ws` comes from, as (name, source) in the order of its main folder: the
/// URL in `.workspace.json`, else its `origin` remote, else its folder. For the Edit workspace
/// dialog.
pub fn repo_sources(ws: &Workspace) -> Vec<(String, String)> {
    let cfg = crate::config::WorkspaceConfig::load(&ws.root.join(crate::config::FILE_NAME)).ok();
    let Some(main) = ws.tickets.iter().find(|t| t.is_main) else {
        return Vec::new();
    };
    main.repos
        .iter()
        .map(|repo| {
            let configured = cfg.as_ref().and_then(|c| c.repos.get(&repo.name)).and_then(|rc| rc.url.clone());
            let source = configured.filter(|u| !u.trim().is_empty()).or_else(|| {
                let origin = crate::git::run(&repo.dir, &["remote", "get-url", "origin"]);
                origin.ok().then(|| origin.out()).filter(|u| !u.is_empty())
            });
            (repo.name.clone(), source.unwrap_or_else(|| repo.dir.display().to_string()))
        })
        .collect()
}

/// *instant* (one `stat`). What a repo field holds: a git URL, or an existing folder (absolute,
/// `~/` expanded). `None` when it is empty or neither.
pub fn parse_repo_source(text: &str) -> Option<RepoSource> {
    crate::workspace_ops::parse_source(text)
}

/// *instant* (a few `stat`s). Why the folder can not be adopted, as [`create_workspace_with_progress`] would
/// refuse it: a link, not a git checkout, a worktree, or part of a workspace. `Ok`: it can.
pub fn check_adoptable(path: &Path) -> Result<(), String> {
    crate::workspace_ops::check_adoptable(path)
}

/// *instant*. Workspace and repo names for a URL or folder: `…/shop-api.git` gives
/// `shop` and `api`; empty strings when nothing usable is in it.
pub fn suggest_names(source: &str) -> SuggestedNames {
    crate::workspace_ops::suggest_names(source)
}

pub use crate::forge::{Account, Forge, Protocol, RemoteInfo, RemoteRepo};

/// *instant*. Whether [`start_sign_in`] (for Bitbucket [`save_bitbucket_token`]) works for `host`
/// (empty: the public one).
pub fn can_sign_in(forge: Forge, host: &str) -> bool {
    crate::forge::login::can_sign_in(forge, host)
}

pub use crate::forge::login::SignIn;

/// *blocking* (a second or two). Starts the browser login of `gh` or `glab`; [`SignIn::finish`]
/// waits for the user there.
pub fn start_sign_in(forge: Forge, host: &str) -> Result<SignIn, String> {
    crate::forge::login::start(forge, host)
}

/// *blocking* (a request, git). Checks a Bitbucket API token and hands it to git's credential helper.
pub fn save_bitbucket_token(token: &str) -> Result<(), String> {
    crate::forge::bitbucket::sign_in(token)
}

/// *blocking* (runs `gh`, `glab` or git). Signs `user` out, for the terminal too.
pub fn forge_sign_out(forge: Forge, host: &str, user: &str) -> Result<(), String> {
    crate::forge::login::sign_out(forge, host, user)
}

/// *blocking* (runs `gh` or `glab`, a second or two). Who is logged in to `host` (empty: the
/// public host) in the host's CLI, and the protocol chosen there.
pub fn forge_account(forge: Forge, host: &str) -> Account {
    crate::forge::account(forge, host)
}

/// *blocking* (runs `gh`, under a second). Makes `user`, one of [`Account::LoggedIn`]'s
/// `others`, the active account of `host` in `gh`, for Tandom and the terminal alike.
pub fn forge_switch_account(forge: Forge, host: &str, user: &str) -> Result<(), String> {
    crate::forge::switch_account(forge, host, user)
}

/// *blocking* (one request per 100 repos). The repos the account of `host` can clone, the most
/// recently pushed first.
pub fn forge_repos(forge: Forge, host: &str) -> Result<Vec<RemoteRepo>, String> {
    crate::forge::list_repos(forge, host)
}

/// *instant*. The repos that match the search text, best first.
pub fn filter_remote_repos<'a>(repos: &'a [RemoteRepo], query: &str) -> Vec<&'a RemoteRepo> {
    crate::forge::filter_repos(repos, query)
}

/// *blocking* (up to 30 s). Checks that `url` can be cloned, as the clone will connect
/// (ssh asks nothing; a host seen for the first time is trusted). `Err` says what to do.
pub fn test_clone_url(url: &str) -> Result<RemoteInfo, String> {
    crate::forge::test_url(url)
}

/// *instant*. The error of [`create_workspace_with_progress`] or [`add_repos`] for a clone of `url`, with
/// what to do when git's error is a common one (SSH key refused, unknown host, login needed).
pub fn explain_clone_error(url: &str, message: &str) -> String {
    crate::forge::explain_clone_error(url, message)
}

struct ProgressLog<'a> {
    progress: &'a mut dyn FnMut(&str),
    warnings: Vec<String>,
}

impl crate::ops::Log for ProgressLog<'_> {
    fn step(&mut self, text: &str) {
        (self.progress)(text);
    }
    fn warn(&mut self, text: &str) {
        self.warnings.push(text.to_string());
    }
}

// ---------------------------------------------------------------------------------------------
// Git menu
// ---------------------------------------------------------------------------------------------

pub use crate::commit_message::RepoChanges as CommitChanges;
pub use crate::diff::{diff_changes, diff_versions, Change as DiffChange, ChangeKind, FileDiff};
pub use crate::gitops::{
    BranchList, BranchOverview, GitError, GitErrorKind, GitPrefs, LocalBranch, Outgoing, PartialFile, UpdateMethod, Version,
};

// The git operations of one checkout. They block (git runs) and never force anything; see each
// function in `crate::gitops` for its guards.
pub use crate::gitops::{
    branch_overview as git_branch_overview,
    branches as git_branches,
    checkout_and_rebase as git_checkout_and_rebase,
    checkout_revision as git_checkout_revision,
    commit_partial as git_commit_partial,
    compare_with as git_compare_with,
    create_branch as git_create_branch,
    create_branch_from as git_create_branch_from,
    delete_branch as git_delete_branch,
    diff_with_working_tree as git_diff_with_working_tree,
    fetch as git_fetch,
    file_diff_renamed as git_file_diff_renamed,
    file_text as git_file_text,
    ignore as git_ignore,
    last_commit_message as git_last_commit_message,
    merge_branch as git_merge,
    outgoing as git_outgoing,
    pull as git_pull,
    pull_into_current as git_pull_into_current,
    push as git_push,
    push_branch as git_push_branch,
    rebase_onto as git_rebase_onto,
    rename_branch as git_rename_branch,
    revert_change as git_revert_change,
    rollback as git_rollback,
    switch_branch as git_switch_branch,
    update as git_update,
    update_branch as git_update_branch,
    update_fast_forward as git_update_fast_forward,
    update_from_base as git_update_from_base,
};

// Pull and merge requests of a ticket's branches, through `gh` and `glab`. See `crate::pulls`.
pub use crate::pulls::{
    base_branch as ticket_base_branch, create as create_pull, default_text as default_pull_text, find as find_pull, noun as pull_noun,
    plan as plan_pull, Checks as PullChecks, NewPull, PrState, PullPlan, PullRequest, Review as PullReview,
};
pub use crate::model::{issue_key, issue_link};

// One pull or merge request: reading it, answering, reviewing and merging. See `crate::review`.
pub use crate::review::{
    act as pull_act, age, candidates as pull_candidates, changes as pull_changes, details as pull_details, failing_part, job_log as pull_job_log,
    list_open as list_open_pulls, review_branch, threads_text, Check as PullCheck, JobRef, MergeMethod, NewLineComment, OpenPull, Person, PickKind,
    PullAction, PullChanges, PullDetails, ReviewerState, Side as LineSide, Thread as PullThread,
};

// Merge conflicts: what is in progress, its conflicted files, and resolving them. See
// `crate::conflicts` and `crate::merge3`.
pub use crate::conflicts::{
    abort as git_abort_operation, accept as git_accept_side, finish as git_finish_operation, resolve as git_resolve_file,
    state as git_in_progress, versions as git_conflict_versions, ConflictFile, InProgress, Operation, SideState, Versions as ConflictVersions,
};
pub use crate::merge3::{Chunk as MergeChunk, ChunkKind as MergeChunkKind, Merge, Side as MergeSide, Taken as MergeTaken};

/// An editor tab's unsaved text and the changes another program made to its file, in one text;
/// `None` when both changed the same lines. `base` is the text the tab last read or wrote.
pub fn merge_unsaved(base: &str, unsaved: &str, on_disk: &str) -> Option<String> {
    crate::merge3::merge_clean(base, unsaved, on_disk)
}

/// What a push of local branch `branch` would send (the Push dialog of a branch's "Push…").
pub fn git_outgoing_of(repo_dir: &Path, branch: &str) -> Result<Outgoing, GitError> {
    crate::gitops::outgoing_of(repo_dir, Some(branch))
}

/// Asks `provider`'s CLI (one-shot, no tools) for a commit message for the ticked files of
/// `repos`; with `amend` for the last commit with them added. `system_prompt`: the stored
/// [`ClaudeSettings::commit_message_instructions`], or empty to use the built-in default. Takes a
/// few seconds.
pub fn generate_commit_message(
    repos: &[CommitChanges],
    amend: bool,
    connection: ClaudeConnection,
    provider: Provider,
    system_prompt: &str,
) -> Result<String, String> {
    crate::commit_message::generate(repos, amend, connection, provider, system_prompt)
}

// ---------------------------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------------------------

/// Shows a notification of the operating system (macOS `osascript`, Linux
/// `notify-send`) without waiting for it. Never fails: without a notifier nothing is shown.
pub fn notify_native(title: &str, body: &str) {
    crate::notify::send(title, body)
}

// ---------------------------------------------------------------------------------------------
// Claude and Codex
// ---------------------------------------------------------------------------------------------

/// *instant* once the PATH is known. Whether there is a DeepSeek API key ([`crate::deepseek`]).
pub fn deepseek_ready() -> bool {
    crate::env::deepseek_key().is_some()
}

pub use crate::cli::{
    installed as installed_cli, installed_once as installed_cli_once, latest as latest_cli,
    update_available as cli_update_available, InstalledCli, UpdateWay,
};
pub use crate::agent::{
    claude_efforts, claude_permission_modes, refresh_models, cli_too_old_for, codex_permission_modes,
    efforts_for, is_full_access, min_cli_version, models_for, note_cli_refused, permission_modes_for, api_key_in_env,
    AgentOutcome, Attachment, ClaudeEvent, ClaudeOptions,
    ClaudeSession, EffortChoice, ModelChoice, ModelFamily, PastSession, PermissionChoice, Provider, Question, QuestionOption,
    RateWindow, TranscriptItem,
};

/// The [`Attachment`] for a file the user picked or dropped: an `Image` for `.png`, `.jpg`,
/// `.jpeg`, `.gif` and `.webp` (reads the bytes now), a `File` for anything else. Errors when the
/// path is not a readable file or the image is over 5 MB.
pub fn attachment_from_path(path: &Path) -> Result<Attachment, String> {
    crate::claude::attachment_from_path(path)
}

/// The conversations Claude Code and Codex have stored for the folder `cwd` (a ticket folder),
/// newest first. This includes conversations held in a terminal in that folder. Empty when there
/// are none or the history folders do not exist; files that can not be read are skipped.
///
/// This reads Claude Code's transcript files (`~/.claude/projects/<folder>/<session id>.jsonl`)
/// and Codex's (`~/.codex/sessions/…/rollout-…-<thread id>.jsonl`), undocumented formats that
/// may change or break with any CLI update; treat the result as a convenience. See
/// [`crate::history`] and [`crate::codex`] for what was and was not verified.
pub fn list_past_sessions(cwd: &Path) -> Vec<PastSession> {
    let mut found = crate::history::list_past_sessions_in(&crate::history::projects_dir(), cwd);
    found.extend(crate::codex::list_past_sessions_in(&crate::codex::codex_home().join("sessions"), cwd));
    let deepseek = crate::history::list_past_sessions_in(&crate::deepseek::projects_dir(), cwd);
    found.extend(deepseek.into_iter().map(|past| PastSession { provider: Provider::DeepSeek, ..past }));
    found.extend(crate::acp::list_past_sessions(cwd));
    found.sort_by(|a, b| b.modified_unix.cmp(&a.modified_unix).then_with(|| a.id.cmp(&b.id)));
    found
}

/// What was said in `provider`'s stored conversation `id` ([`SessionInfo::id`],
/// [`PastSession::id`]) of the folder `cwd`, oldest first, at most the newest 400 items. For
/// showing a resumed conversation. Reads the same undocumented transcript files as
/// [`list_past_sessions`], so it is best effort: empty when nothing can be read. Reads a whole
/// file; call it off the UI thread.
pub fn load_past_transcript(provider: Provider, cwd: &Path, id: &str) -> Vec<TranscriptItem> {
    match provider {
        Provider::Claude => crate::history::load_transcript_in(&crate::history::projects_dir(), cwd, id),
        Provider::Codex => crate::codex::load_transcript_in(&crate::codex::codex_home().join("sessions"), id),
        Provider::DeepSeek => crate::history::load_transcript_in(&crate::deepseek::projects_dir(), cwd, id),
        Provider::Copilot | Provider::Kimi | Provider::Antigravity => crate::acp::load_transcript(provider, cwd, id),
    }
}

pub use crate::sound::{Sound, SoundChoices};

/// Plays a short system sound without waiting for it. Never fails: when the platform has no
/// player, nothing is heard. `chosen`: the user's choice ([`ClaudeSettings::sound_name`]).
pub fn play_sound(sound: Sound, chosen: Option<&str>) {
    crate::sound::play(sound, chosen)
}

/// The sounds to choose from; `None` where the sound cannot be chosen (Linux).
pub fn sound_choices() -> Option<SoundChoices> {
    crate::sound::choices()
}

/// The folder for the user's own sounds ([`SoundChoices::own`]), made when it is not there yet.
pub fn own_sounds_dir() -> Result<PathBuf, String> {
    crate::sound::make_own_dir().map_err(|e| e.to_string())
}

/// The name of what [`play_sound`] plays: `chosen`, or the default when that file is gone.
pub fn sound_in_use(sound: Sound, chosen: Option<&str>) -> String {
    crate::sound::name_in_use(sound, chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::test_support::{commit_all, git, init_repo};

    /// A real repo with one commit on branch `main`.
    fn repo(dir: &Path) {
        init_repo(dir, "main");
        fs::write(dir.join("README.md"), "hi\n").unwrap();
        commit_all(dir, "init");
    }

    /// `<tmp>/projects/acme` with clones `backend` and `frontend` in `main`.
    fn fixture() -> (tempfile::TempDir, PathBuf, Workspace) {
        let tmp = tempfile::tempdir().unwrap();
        let projects = fs::canonicalize(tmp.path()).unwrap().join("projects");
        let root = projects.join("acme");
        repo(&root.join("main/backend"));
        repo(&root.join("main/frontend"));
        fs::write(root.join(".workspace.json"), r#"{"name":"acme","repos":{"backend":{},"frontend":{}}}"#).unwrap();
        let ws = load_workspace(&root).unwrap();
        (tmp, projects, ws)
    }

    fn worktree_choice(repo: &str) -> RepoChoice {
        RepoChoice { repo: repo.into(), worktree: true, base_branch: None }
    }

    fn kinds(ticket: &Ticket) -> Vec<(&str, RepoKind)> {
        ticket.repos.iter().map(|r| (r.name.as_str(), r.kind)).collect()
    }

    #[test]
    fn discovery_reads_the_disk() {
        let (_tmp, projects, ws) = fixture();
        assert_eq!(discover_workspaces(&projects), vec![ws.clone()]);
        assert_eq!((ws.name.as_str(), ws.single_repo, ws.tickets.len()), ("acme", false, 1));
        assert!(ws.tickets[0].is_main);
        assert_eq!(kinds(&ws.tickets[0]), [("backend", RepoKind::Clone), ("frontend", RepoKind::Clone)]);
        assert!(load_workspace(&projects).is_none());
        assert!(discover_workspaces(&projects.join("nope")).is_empty());
        assert_eq!(repo_status(&ws.tickets[0].repos[0].dir).branch.as_deref(), Some("main"));
    }

    #[test]
    fn files_go_through_the_real_module() {
        let dir = tempfile::tempdir().unwrap();
        for d in ["src", ".git", "node_modules"] {
            fs::create_dir(dir.path().join(d)).unwrap();
        }
        let file = dir.path().join("a.php");
        write_text(&file, "<?php // héllo\n").unwrap();
        assert_eq!(read_text(&file).unwrap(), "<?php // héllo\n");
        let names: Vec<_> = list_dir(dir.path()).into_iter().map(|e| (e.name, e.is_dir)).collect();
        assert_eq!(names, [("src".to_string(), true), ("a.php".to_string(), false)]);
        assert_eq!(language_for(&file), "php");
        fs::write(&file, b"a\0b").unwrap();
        assert!(read_text(&file).unwrap_err().contains("binary"));
    }

    #[test]
    fn create_check_and_finish_a_ticket() {
        let (_tmp, projects, ws) = fixture();
        let root = ws.root.clone();

        // refused: nothing is created
        assert!(create_ticket(&ws, "../evil", "feature/x", &[worktree_choice("backend")]).is_err());
        assert!(create_ticket(&ws, "main", "feature/x", &[worktree_choice("backend")]).is_err());
        let none = [RepoChoice { repo: "backend".into(), worktree: false, base_branch: None }];
        assert_eq!(create_ticket(&ws, "T-0", "feature/T-0", &none).unwrap_err(), "Pick at least one repo");
        assert!(!root.join("T-0").exists());

        // one worktree, one repo left in main, one that does not exist
        let choices = [
            worktree_choice("backend"),
            RepoChoice { repo: "frontend".into(), worktree: false, base_branch: None },
            worktree_choice("ghost"),
        ];
        let created = create_ticket(&ws, "LOGIN-9/form", "feature/LOGIN-9/form", &choices).unwrap();
        let ticket = created.ticket.clone();
        assert_eq!((ticket.name.as_str(), ticket.is_main), ("LOGIN-9-form", false));
        assert_eq!(ticket.dir, root.join("LOGIN-9-form"));
        assert_eq!(kinds(&ticket), [("backend", RepoKind::Worktree), ("frontend", RepoKind::Attached)]);
        assert_eq!(ticket.repos[1].dir, root.join("main/frontend"));
        assert!(!ticket.dir.join("frontend").exists()); // nothing on disk for an unchosen repo
        assert_eq!(created.warnings.len(), 1, "{:?}", created.warnings);
        assert!(created.warnings[0].starts_with("ghost: "), "{:?}", created.warnings);
        assert_eq!(repo_status(&ticket.repos[0].dir).branch.as_deref(), Some("feature/LOGIN-9/form"));
        assert!(projects.join("acme-login-9-form-backend").is_symlink());
        // discovery sees the same ticket
        assert_eq!(load_workspace(&root).unwrap().tickets[1], ticket);

        // an uncommitted file (the fixture has no remote, so its commits count as not pushed)
        let wt = &ticket.repos[0].dir;
        fs::write(wt.join("new.txt"), "work\n").unwrap();
        let problems = check_before_finish(&ticket);
        assert_eq!(
            problems.iter().map(|p| (p.repo.as_str(), p.kind)).collect::<Vec<_>>(),
            [("backend", ProblemKind::Uncommitted), ("backend", ProblemKind::Unpushed)]
        );

        // Err = refused, nothing removed
        let refused = finish_ticket(&ticket, false, true, true).unwrap_err();
        assert!(refused.contains("Nothing was removed") && refused.contains("backend"), "{refused}");
        assert!(wt.join("new.txt").is_file());
        assert!(projects.join("acme-login-9-form-backend").is_symlink());
        let main = load_workspace(&root).unwrap().tickets[0].clone();
        assert!(finish_ticket(&main, true, true, true).is_err());
        assert!(check_before_finish(&main).is_empty());
        assert!(root.join("main/backend/README.md").is_file());

        // Ok with removed = false: a file that belongs to no repo keeps the folder
        git(wt, &["add", "."]);
        git(wt, &["commit", "-q", "-m", "work"]);
        fs::write(ticket.dir.join("NOTES.txt"), "mine\n").unwrap();
        let kinds_now: Vec<_> = check_before_finish(&ticket).iter().map(|p| p.kind).collect();
        assert_eq!(kinds_now, [ProblemKind::Unpushed, ProblemKind::Leftover]);
        let partly = finish_ticket(&ticket, false, true, true).unwrap();
        assert!(!partly.removed);
        assert!(partly.deleted_branches.is_empty());
        assert_eq!(partly.kept.len(), 2, "{:?}", partly.kept); // the unmerged branch and the folder
        assert!(partly.kept[1].contains("NOTES.txt"), "{:?}", partly.kept);
        assert_eq!(partly.messages[0], "backend: worktree removed");
        assert!(partly.kept.iter().all(|k| partly.messages.contains(k)));
        assert!(ticket.dir.join("NOTES.txt").is_file() && !wt.exists());
        assert!(!projects.join("acme-login-9-form-backend").is_symlink());

        // Ok with removed = true, once the leftover is gone
        fs::remove_file(ticket.dir.join("NOTES.txt")).unwrap();
        let done = finish_ticket(&ticket, false, true, true).unwrap();
        assert!(done.removed && done.kept.is_empty(), "{done:?}");
        assert!(!ticket.dir.exists());
        assert_eq!(load_workspace(&root).unwrap().tickets.len(), 1);
    }

    #[test]
    fn claude_surface() {
        // every Claude row is a concrete model+version, and so is the fallback
        let models = claude_models();
        assert!(models.contains(&ModelChoice { id: Some(default_claude_model()), label: "Opus 5.6".into() }));
        assert!(models.iter().all(|m| m.id.is_some() && !m.label.is_empty()));
        let families = claude_model_families();
        assert_eq!(families[0].label, "Opus");
        assert!(families.iter().all(|f| !f.models.is_empty() && f.models.iter().all(|m| m.id.is_some())));

        // every effort and permission mode offered is one the command line passes on
        let efforts = claude_efforts();
        assert_eq!(efforts[0], EffortChoice { id: None, label: "Default".into() });
        let ids: Vec<_> = efforts.iter().filter_map(|e| e.id.as_deref()).collect();
        assert_eq!(ids, crate::claude::EFFORTS);
        assert!(ids.iter().all(|id| crate::claude::effort_arg(Some(id)) == Some(*id)));
        let modes: Vec<_> = claude_permission_modes().iter().map(|m| m.id).collect();
        assert_eq!(modes, ["acceptEdits", "plan", "manual", "auto", "bypassPermissions"]);
        assert!(modes.iter().all(|id| crate::claude::permission_mode_arg(Some(id)) == *id));
        assert!(claude_permission_modes().iter().all(|m| !m.label.is_empty() && !m.hint.is_empty()));
        let full: Vec<_> = modes.iter().filter(|id| is_full_access(id)).collect();
        assert_eq!(full, [&"bypassPermissions"]);
        assert!(!is_full_access("nonsense") && !is_full_access(""));

        // fails before any process is started
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let started = ClaudeSession::start(&gone, &ClaudeOptions::default(), |_| {});
        assert!(started.is_err());

        let file = dir.path().join("notes.md");
        fs::write(&file, "x").unwrap();
        assert_eq!(attachment_from_path(&file), Ok(Attachment::File(file)));
        assert!(list_past_sessions(&gone).is_empty());
    }

    #[test]
    fn a_model_the_installed_cli_is_too_old_for_is_known_before_it_is_picked() {
        let listed = "claude-opus-5-5";
        let needed = min_cli_version(listed).expect("its requirement is listed");
        assert_eq!(cli_too_old_for(listed, Some("2.1.159")).as_deref(), Some(needed.as_str()));
        assert_eq!(cli_too_old_for(listed, Some(&needed)), None, "exactly the version asked for is enough");
        assert_eq!(cli_too_old_for(listed, Some("9.0.0")), None);
        // nothing known, or a CLI that did not say its version: the model is offered
        assert_eq!(cli_too_old_for("claude-made-up-9", Some("2.1.159")), None);
        assert_eq!(cli_too_old_for(listed, None), None);

        // what the CLI says when it refuses one, and what it says about anything else
        let refusal = "API Error: 400 Claude Code 2.1.159 does not support this model; version 2.1.280 or newer is required. \
                       Run 'claude update', or update the Claude desktop app, then try again.";
        assert_eq!(note_cli_refused("claude-test-only-1", refusal).as_deref(), Some("2.1.280"));
        assert_eq!(note_cli_refused("claude-test-only-2", "API Error: 500 Internal server error"), None);
        assert_eq!(note_cli_refused("claude-test-only-2", "does not support this model; version soon or newer is required"), None);

        // and from then on the picker greys that model out without being told again
        assert_eq!(cli_too_old_for("claude-test-only-1", Some("2.1.159")).as_deref(), Some("2.1.280"));
        assert_eq!(cli_too_old_for("claude-test-only-1", Some("2.1.280")), None);
        assert_eq!(cli_too_old_for("claude-test-only-2", Some("2.1.159")), None);
    }

    #[test]
    fn providers() {
        // Codex: the modes offered are the sandboxes the command line passes on
        let modes: Vec<_> = codex_permission_modes().iter().map(|m| m.id).collect();
        assert_eq!(modes, ["workspace-write", "read-only", "danger-full-access"]);
        assert!(modes.iter().all(|id| crate::codex::sandbox_arg(Some(id)) == *id));
        assert!(is_full_access("danger-full-access") && !is_full_access("workspace-write"));
        let efforts: Vec<_> = efforts_for(Provider::Codex).iter().filter_map(|e| e.id.clone()).collect();
        assert_eq!(efforts, crate::codex::EFFORTS);
        assert_eq!(models_for(Provider::Codex)[0], ModelChoice { id: None, label: "Default".into() });
        assert_eq!(models_for(Provider::Claude), claude_models());

        // the settings keep a default per provider, and never hand out another provider's mode
        let mut settings = ClaudeSettings::default();
        assert_eq!(settings.permission_mode_for(Provider::Claude), "acceptEdits");
        assert_eq!(settings.permission_mode_for(Provider::Codex), "workspace-write");
        settings.set_permission_mode(Provider::Codex, "bypassPermissions".into());
        assert_eq!(settings.permission_mode_for(Provider::Codex), "workspace-write");
        settings.set_permission_mode(Provider::Codex, "read-only".into());
        settings.set_default_model(Provider::Codex, Some("gpt-6-luna".into()));
        assert_eq!(settings.permission_mode_for(Provider::Codex), "read-only");
        assert_eq!(settings.default_model_for(Provider::Codex).as_deref(), Some("gpt-6-luna"));
        assert_eq!(settings.default_model_for(Provider::Claude), None);

        // settings from before Codex, and agents this version does not know
        let old: ClaudeSettings = serde_json::from_str(r#"{"permissionMode":"plan"}"#).unwrap();
        assert_eq!((old.provider, old.permission_mode_for(Provider::Claude)), (Provider::Claude, "plan".to_string()));
        assert_eq!(old.permission_mode_for(Provider::Codex), "workspace-write");
        let odd: ClaudeSettings =
            serde_json::from_str(r#"{"provider":"gemini","agents":{"gemini":{"defaultModel":"x"},"codex":{"defaultModel":"gpt-6-luna"}}}"#).unwrap();
        assert_eq!(odd.provider, Provider::Claude);
        assert_eq!(odd.agents.keys().collect::<Vec<_>>(), [&Provider::Codex]);
        assert_eq!(odd.default_model_for(Provider::Codex).as_deref(), Some("gpt-6-luna"));
        let broken: ClaudeSettings = serde_json::from_str(r#"{"agents":7}"#).unwrap();
        assert!(broken.agents.is_empty());
        // round trip: Claude stays at the top level, the others under "agents"
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains(r#""agents":{"codex":{"defaultModel":"gpt-6-luna""#), "{text}");
        assert_eq!(serde_json::from_str::<ClaudeSettings>(&text).unwrap(), settings);
        assert!(Provider::ALL.iter().all(|p| !p.about().is_empty() && !p.sign_in_hint().is_empty() && !p.vendor().is_empty()));

        let dir = tempfile::tempdir().unwrap();
        let options = ClaudeOptions { provider: Provider::Codex, resume: Some("t-1".into()), program: Some("/bin/sh".into()), ..ClaudeOptions::default() };
        let session = ClaudeSession::start(dir.path(), &options, |_| {}).unwrap();
        assert_eq!((session.provider(), session.session_id().as_deref(), session.has_exited()), (Provider::Codex, Some("t-1"), false));
    }

    #[test]
    fn app_state_file_and_helpers() {
        assert!(AppState::file().ends_with("tandom/state.json"));
        let mut state = AppState::default();
        let dir = Path::new("/p/acme/T-1");
        assert!(state.sessions_for(dir).is_empty());
        assert_eq!(state.active_session_for(dir), None);
        state.sessions.insert(AppState::key(dir), vec![SessionInfo::default(), SessionInfo::default()]);
        assert_eq!(state.active_session_for(dir), Some(0));
        state.active_session.insert(AppState::key(dir), 1);
        assert_eq!(state.active_session_for(dir), Some(1));
        state.active_session.insert(AppState::key(dir), 2);
        assert_eq!(state.active_session_for(dir), Some(0));
    }
}
