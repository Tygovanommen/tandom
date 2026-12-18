//! The API the UI codes against: `tandom_core::api`. Everything here is real; the work is done in the
//! other modules of this crate and this file holds the shared types and thin entry points.
//!
//! - **Workspaces**: [`discover_workspaces`], [`load_workspace`], [`load_folder`], [`repo_status`],
//!   [`sync_links`];
//!   types [`Workspace`], [`Ticket`], [`TicketRepo`], [`RepoKind`], [`RepoStatus`], [`FileChange`].
//! - **Files**: [`list_dir`], [`read_text`], [`write_text`], [`changed_on_disk`], [`save_recovered`],
//!   [`language_for`], [`create_file`], [`create_dir`], [`paste_into`], [`delete_path`];
//!   [`FileEntry`].
//! - **Tickets**: [`create_ticket`] ([`RepoChoice`], [`CreateResult`]), [`check_before_finish`]
//!   ([`Problem`], [`ProblemKind`]), [`finish_ticket`] ([`FinishResult`]).
//! - **New workspace**: [`create_workspace`], [`create_workspace_with_progress`], [`add_repos`]
//!   ([`NewRepo`], [`CreateWorkspaceResult`]), [`edit_workspace`] ([`EditWorkspaceResult`]),
//!   [`repo_sources`], [`parse_repo_source`] ([`RepoSource`]),
//!   [`check_adoptable`], [`suggest_names`] ([`SuggestedNames`]).
//! - **Clone repository** (GitHub, GitLab, any URL): [`forge_account`] ([`Forge`], [`Account`],
//!   [`Protocol`]), [`forge_repos`] ([`RemoteRepo`]), [`filter_remote_repos`], [`test_clone_url`]
//!   ([`RemoteInfo`]).
//! - **Git menu**: [`git_fetch`], [`git_pull`], [`git_push`], [`git_commit`], [`git_branches`],
//!   [`git_create_branch`], [`git_switch_branch`] ([`GitError`], [`GitErrorKind`], [`BranchList`]).
//! - **Git workflow** (branches popup, Update Project, diff, Commit tool window):
//!   [`git_branch_overview`], [`git_create_branch_from`], [`git_delete_branch`], [`git_merge`],
//!   [`git_rebase_onto`], [`git_update`] ([`UpdateMethod`], [`GitPrefs`]), [`git_outgoing`],
//!   [`git_compare_with`], [`git_amend`], [`git_last_commit_message`],
//!   [`generate_commit_message`] ([`CommitChanges`]), [`git_file_text`]
//!   ([`Version`]), [`git_file_diff`], [`git_rollback`], [`diff_versions`] ([`FileDiff`]).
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
//! - **Sound**: [`play_sound`] ([`Sound`]).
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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    /// A plain folder opened with "Open folder…" ([`load_folder`]): no `.workspace.json`, no
    /// tickets. Its one ticket is the folder itself (`is_main`, named after the folder) with one
    /// repo, the folder, which need not be a git checkout. Also `single_repo`.
    pub folder: bool,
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
    /// The ticket has no checkout of its own for this repo, so the clone in `main` is shown:
    /// `TicketRepo::dir` is `main/<repo>`. Nothing exists on disk in the ticket folder for it
    /// (a link `<ticket>/<repo>` that leads to `main/<repo>` is also reported like this).
    /// It is not branched for the ticket, and finishing the ticket does not touch it.
    Attached,
    /// In the config, but there is no checkout in this ticket nor in `main`. Also a
    /// `<ticket>/<repo>` that is a link to anything other than `main/<repo>`.
    Missing,
}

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

/// Files larger than this are not opened in the editor.
pub const MAX_TEXT_BYTES: u64 = 5 * 1024 * 1024;

/// Reads a UTF-8 text file. Errors (as a message for the user) on folders, binary files and
/// files over [`MAX_TEXT_BYTES`].
pub fn read_text(path: &Path) -> Result<String, String> {
    crate::files::read_text(path)
}

/// File extensions (lower case) shown as a picture instead of as text.
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "svg"];

/// True when `path` is a picture the editor shows as an image (by its extension).
pub fn is_image(path: &Path) -> bool {
    crate::files::is_image(path)
}

/// What the image viewer shows under a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageInfo {
    /// Width and height in pixels; `None` when the header could not be read.
    pub dimensions: Option<(usize, usize)>,
    pub bytes: u64,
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

/// Makes an empty file `name` in `dir` and returns its path. `name` may hold folders
/// ("Http/Kernel.php"), which are made too; it can not leave `dir`. Errors when it exists.
pub fn create_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    crate::files::create_file(dir, name)
}

/// Makes the folder `name` (and the folders above it) in `dir`. Errors when it exists.
pub fn create_dir(dir: &Path, name: &str) -> Result<PathBuf, String> {
    crate::files::create_dir(dir, name)
}

/// Copies files and folders into `dir` (APFS clones on macOS); a taken name gets a Finder-style
/// "name copy.ext". Returns the new paths.
pub fn paste_into(dir: &Path, sources: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    crate::files::paste_into(dir, sources)
}

/// Deletes a file or folder for good. A link is removed, never what it points to.
pub fn delete_path(path: &Path) -> Result<(), String> {
    crate::copy::delete_recursively(path)
}

/// The language id for syntax highlighting, by file name: "php", "javascript", "typescript",
/// "tsx", "json", "markdown", "css", "html" (also Vue and Blade), else "text".
pub fn language_for(path: &Path) -> &'static str {
    crate::files::language_for(path)
}

// ---------------------------------------------------------------------------------------------
// Ticket operations
// ---------------------------------------------------------------------------------------------

/// What to do with one repo when creating a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoChoice {
    /// Repo name from the workspace config.
    pub repo: String,
    /// True: create a worktree on the ticket branch in `<ticket>/<repo>`. False: nothing is
    /// created on disk for this repo; the ticket then shows the clone in `main`
    /// ([`RepoKind::Attached`]). Leaving the repo out of the list does the same.
    pub worktree: bool,
    /// Branch to start from: a plain name (the local branch, else origin's) or a full ref
    /// (`refs/heads/develop`, `refs/remotes/origin/develop`). `None` uses the repo's configured
    /// base branch, else its default branch.
    pub base_branch: Option<String>,
}

/// A ticket that was created, and what went wrong on the way.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateResult {
    /// The new ticket as it is on disk.
    pub ticket: Ticket,
    /// One sentence each, to show to the user: a repo whose worktree could not be created while
    /// another one worked, a fetch that failed (the local state was used), a file that could not
    /// be copied from `main`, a link that could not be made. Empty when all went well.
    pub warnings: Vec<String>,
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
    if ws.folder {
        return Err(format!("{} is a folder, not a workspace: it has no tickets.", ws.name));
    }
    let mut log = crate::ops::CollectLog::default();
    let ticket = crate::ops::create_ticket_logged(ws, key, branch, choices, &mut log)?;
    Ok(CreateResult { ticket, warnings: log.warnings })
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
    /// Files git ignores (a `.env` edited in the ticket, a local database) that finishing deletes
    /// with the worktree. Only those that are not the same in `main`, so copies of `.env`,
    /// `vendor/` and `node_modules/` that were never changed are left out.
    Ignored,
    /// The check itself failed (git error).
    Error,
}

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

/// What [`finish_ticket`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FinishResult {
    /// True when the ticket folder is gone. False: the ticket is partly finished, see `kept`.
    pub removed: bool,
    /// Branches that were deleted because they were fully merged, as "repo: branch".
    pub deleted_branches: Vec<String>,
    /// Things that are still there, one sentence each: a worktree git would not remove, a
    /// branch that is not merged, the folder because it holds other files, a link or config
    /// entry that could not be removed. Can be non-empty when `removed` is true (for example
    /// "kept branch ... (not fully merged)").
    pub kept: Vec<String>,
    /// Everything that was done or not done, in order, one line each (the lines of `kept` are
    /// among them), e.g. "backend: worktree removed". For a details view.
    pub messages: Vec<String>,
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
pub fn finish_ticket(ticket: &Ticket, force: bool, delete_merged: bool) -> Result<FinishResult, String> {
    crate::ops::finish_ticket(ticket, force, delete_merged)
}

/// Makes the missing Herd links next to the workspace (`acme-backend`, `acme-login-42-backend`)
/// for the clones in `main` and for every ticket's own worktrees, and removes links of this
/// workspace whose target is gone. Never replaces anything that is already there. Returns
/// warnings for the user (a name that is taken, a link that could not be made); empty when all
/// is in order. `ws` should be fresh from [`discover_workspaces`] or [`load_workspace`].
pub fn sync_links(ws: &Workspace) -> Vec<String> {
    let mut warnings = Vec::new();
    if ws.folder {
        // A plain folder has no workspace around it to put links in.
        return warnings;
    }
    let scope = crate::links::LinkScope { root: &ws.root, name: &ws.name, single_repo: ws.single_repo };
    let mut warn = |text: String| warnings.push(text);
    for ticket in &ws.tickets {
        for repo in &ticket.repos {
            // Attached repos live in main and get their link there
            if matches!(repo.kind, RepoKind::Clone | RepoKind::Worktree) {
                crate::links::create(&scope, &ticket.name, &repo.name, &mut warn);
            }
        }
    }
    crate::links::tidy(&scope, &mut warn);
    warnings
}

// ---------------------------------------------------------------------------------------------
// New workspace, add repo
// ---------------------------------------------------------------------------------------------

pub use crate::workspace_ops::{NewRepo, RepoSource, SuggestedNames};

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
/// Clones (timeout 10 minutes per repo), so it can take a while.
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
pub fn create_workspace(projects_dir: &Path, name: &str, repos: &[NewRepo]) -> Result<CreateWorkspaceResult, String> {
    create_workspace_with_progress(projects_dir, name, repos, &mut |_| {})
}

/// [`create_workspace`], telling `progress` what it is doing ("Cloning git@…", "Moving shop to
/// main/backend"). `progress` is called on the calling thread.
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
/// [`create_workspace`] does (same checks, all or nothing). Refused for a single-repo workspace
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

/// *instant* (a few `stat`s). Why the folder can not be adopted, as [`create_workspace`] would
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

/// *blocking* (runs `gh` or `glab`, a second or two). Who is logged in to `host` (empty: the
/// public host) in the host's CLI, and the protocol chosen there.
pub fn forge_account(forge: Forge, host: &str) -> Account {
    crate::forge::account(forge, host)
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

/// *instant*. The error of [`create_workspace`] or [`add_repos`] for a clone of `url`, with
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

pub use crate::gitops::{BranchList, GitError, GitErrorKind};

/// `git fetch --all --prune` in one checkout. Changes no branch and no file. `Ok` is one line
/// for the user ("Fetched. 2 commits to pull.").
pub fn git_fetch(repo_dir: &Path) -> Result<String, GitError> {
    crate::gitops::fetch(repo_dir)
}

/// `git pull --ff-only`, or `git pull --rebase` when `rebase` is set. Without `rebase` nothing is
/// merged: a branch that can not be fast-forwarded gives [`GitErrorKind::CannotFastForward`] and
/// stays as it is; offer "Pull with rebase" then. A rebase that hits a conflict is undone
/// ([`GitErrorKind::Conflict`]).
pub fn git_pull(repo_dir: &Path, rebase: bool) -> Result<String, GitError> {
    crate::gitops::pull(repo_dir, rebase)
}

/// `git push`, or `git push -u origin <branch>` for a branch without an upstream. Never forces.
pub fn git_push(repo_dir: &Path) -> Result<String, GitError> {
    crate::gitops::push(repo_dir)
}

/// Commits exactly `paths` ([`FileChange::path`] values: modified, untracked or deleted files)
/// with `message`. Other staged changes stay staged and other files stay as they are; see
/// [`crate::gitops::commit`] for the details.
pub fn git_commit(repo_dir: &Path, paths: &[String], message: &str) -> Result<String, GitError> {
    crate::gitops::commit(repo_dir, paths, message)
}

/// The current branch, the local branches and the branches that only exist on a remote.
pub fn git_branches(repo_dir: &Path) -> Result<BranchList, GitError> {
    crate::gitops::branches(repo_dir)
}

/// Creates a branch at the current commit and switches to it; local changes come along.
pub fn git_create_branch(repo_dir: &Path, name: &str) -> Result<String, GitError> {
    crate::gitops::create_branch(repo_dir, name)
}

/// Switches branch. When local changes are in the way git refuses
/// ([`GitErrorKind::LocalChanges`]) and nothing changes; nothing is ever discarded.
pub fn git_switch_branch(repo_dir: &Path, name: &str) -> Result<String, GitError> {
    crate::gitops::switch_branch(repo_dir, name)
}

pub use crate::diff::{diff_versions, Change as DiffChange, ChangeKind, FileDiff};
pub use crate::gitops::{BranchOverview, GitPrefs, LocalBranch, Outgoing, UpdateMethod, Version};

/// Every local branch (with upstream and ahead/behind) and remote branch, for the branches popup.
pub fn git_branch_overview(repo_dir: &Path) -> Result<BranchOverview, GitError> {
    crate::gitops::branch_overview(repo_dir)
}

/// Creates a branch from `start` (local or `origin/x`) and switches to it.
pub fn git_create_branch_from(repo_dir: &Path, name: &str, start: &str) -> Result<String, GitError> {
    crate::gitops::create_branch_from(repo_dir, name, start)
}

/// `git branch -d`: refuses unmerged branches and the current branch; never forces.
pub fn git_delete_branch(repo_dir: &Path, name: &str) -> Result<String, GitError> {
    crate::gitops::delete_branch(repo_dir, name)
}

/// Merges `branch` into the current branch. Refuses with uncommitted changes; a conflict is
/// aborted ([`GitErrorKind::Conflict`]) and the branch stays as it was.
pub fn git_merge(repo_dir: &Path, branch: &str) -> Result<String, GitError> {
    crate::gitops::merge_branch(repo_dir, branch)
}

/// Rebases the current branch onto `branch`; same guards as [`git_merge`].
pub fn git_rebase_onto(repo_dir: &Path, branch: &str) -> Result<String, GitError> {
    crate::gitops::rebase_onto(repo_dir, branch)
}

/// Update Project for one checkout: fetch, then fast-forward, or merge/rebase as `method` says.
/// See [`crate::gitops::update`].
pub fn git_update(repo_dir: &Path, method: UpdateMethod) -> Result<String, GitError> {
    crate::gitops::update(repo_dir, method)
}

/// Update Project without merge or rebase: fetch and fast-forward; `CannotFastForward` (nothing
/// changed) when the branch and its upstream both have new commits.
pub fn git_update_fast_forward(repo_dir: &Path) -> Result<String, GitError> {
    crate::gitops::update_fast_forward(repo_dir)
}

/// What a push of the current branch would send, for the Push dialog.
pub fn git_outgoing(repo_dir: &Path) -> Result<Outgoing, GitError> {
    crate::gitops::outgoing(repo_dir)
}

/// Files that differ between `branch` and HEAD ("Compare with current").
pub fn git_compare_with(repo_dir: &Path, branch: &str) -> Result<Vec<FileChange>, GitError> {
    crate::gitops::compare_with(repo_dir, branch)
}

pub use crate::gitops::PartialFile;

/// Undoes one change of a file on disk (back to HEAD); see [`crate::gitops::revert_change`].
pub fn git_revert_change(repo_dir: &Path, path: &str, change: &DiffChange) -> Result<String, GitError> {
    crate::gitops::revert_change(repo_dir, path, change)
}

/// [`git_commit`] / [`git_amend`] where the files in `partial` only get some of their changes;
/// see [`crate::gitops::commit_partial`].
pub fn git_commit_partial(repo_dir: &Path, paths: &[String], partial: &[PartialFile], message: &str, amend: bool) -> Result<String, GitError> {
    crate::gitops::commit_partial(repo_dir, paths, partial, message, amend)
}

/// Amends the last commit with `paths` and `message`; refused when it is already pushed.
pub fn git_amend(repo_dir: &Path, paths: &[String], message: &str) -> Result<String, GitError> {
    crate::gitops::amend(repo_dir, paths, message)
}

/// The message of the last commit (to prefill "Amend"); `None` without commits.
pub fn git_last_commit_message(repo_dir: &Path) -> Option<String> {
    crate::gitops::last_commit_message(repo_dir)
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

pub use crate::commit_message::RepoChanges as CommitChanges;

/// The text of a file in a version (`HEAD`, a branch, or the work tree); `Ok(None)` when it does
/// not exist there. Binary and files over 5 MB are an error.
pub fn git_file_text(repo_dir: &Path, path: &str, version: &Version) -> Result<Option<String>, GitError> {
    crate::gitops::file_text(repo_dir, path, version)
}

/// Reads `path` in `left` (old) and `right` (new) and compares them: change blocks plus a
/// full-context patch for the diff viewer.
pub fn git_file_diff(repo_dir: &Path, path: &str, left: &Version, right: &Version) -> Result<FileDiff, GitError> {
    crate::gitops::file_diff(repo_dir, path, left, right)
}

/// [`git_file_diff`] of a renamed file: `left_path` is its name in `left`.
pub fn git_file_diff_renamed(repo_dir: &Path, left_path: &str, path: &str, left: &Version, right: &Version) -> Result<FileDiff, GitError> {
    crate::gitops::file_diff_renamed(repo_dir, left_path, path, left, right)
}

/// What a push of local branch `branch` would send (the Push dialog of a branch's "Push…").
pub fn git_outgoing_of(repo_dir: &Path, branch: &str) -> Result<Outgoing, GitError> {
    crate::gitops::outgoing_of(repo_dir, Some(branch))
}

/// Files that differ between `branch` and the working tree ("Show Diff with Working Tree").
pub fn git_diff_with_working_tree(repo_dir: &Path, branch: &str) -> Result<Vec<FileChange>, GitError> {
    crate::gitops::diff_with_working_tree(repo_dir, branch)
}

/// "Checkout and Rebase onto Current"; see [`crate::gitops::checkout_and_rebase`].
pub fn git_checkout_and_rebase(repo_dir: &Path, branch: &str) -> Result<String, GitError> {
    crate::gitops::checkout_and_rebase(repo_dir, branch)
}

/// Fast-forwards a local branch that is not checked out from its upstream ("Update").
pub fn git_update_branch(repo_dir: &Path, branch: &str) -> Result<String, GitError> {
    crate::gitops::update_branch(repo_dir, branch)
}

/// Pushes one local branch (the current one like [`git_push`]). Never forces.
pub fn git_push_branch(repo_dir: &Path, branch: &str) -> Result<String, GitError> {
    crate::gitops::push_branch(repo_dir, branch)
}

/// `git branch -m`; refuses a name that exists.
pub fn git_rename_branch(repo_dir: &Path, old: &str, new: &str) -> Result<String, GitError> {
    crate::gitops::rename_branch(repo_dir, old, new)
}

/// "Pull into 'current' Using Merge/Rebase" of a remote branch.
pub fn git_pull_into_current(repo_dir: &Path, branch: &str, rebase: bool) -> Result<String, GitError> {
    crate::gitops::pull_into_current(repo_dir, branch, rebase)
}

/// "Checkout Tag or Revision…": a branch is switched to, anything else checked out detached.
pub fn git_checkout_revision(repo_dir: &Path, rev: &str) -> Result<String, GitError> {
    crate::gitops::checkout_revision(repo_dir, rev)
}

/// **Destroys local changes** of the given files (PhpStorm's Rollback): back to HEAD, new files
/// deleted. Only after the user confirmed. See [`crate::gitops::rollback`] for the guards.
pub fn git_rollback(repo_dir: &Path, paths: &[String]) -> Result<String, GitError> {
    crate::gitops::rollback(repo_dir, paths)
}

/// Adds a new file or folder to the repo's `.gitignore` (PhpStorm's "Add to .gitignore").
pub fn git_ignore(repo_dir: &Path, path: &str) -> Result<String, GitError> {
    crate::gitops::ignore(repo_dir, path)
}

// ---------------------------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------------------------

/// Shows a notification of the operating system (macOS `osascript`, Windows tray balloon, Linux
/// `notify-send`) without waiting for it. Never fails: without a notifier nothing is shown.
pub fn notify_native(title: &str, body: &str) {
    crate::notify::send(title, body)
}

// ---------------------------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------------------------

/// Which coding agent a session talks to. Each runs its own CLI with its own login; a
/// conversation stays with the provider it was started with.
///
/// To add an agent: a variant here and in [`Provider::ALL`], the match arms the compiler then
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
}

impl Provider {
    /// Every provider, in the order the pickers list them.
    pub const ALL: [Provider; 2] = [Provider::Claude, Provider::Codex];

    /// The short name: "Claude", "Codex".
    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "Claude",
            Provider::Codex => "Codex",
        }
    }

    /// The CLI's name in texts about it: "Claude Code", "Codex".
    pub fn cli_name(self) -> &'static str {
        match self {
            Provider::Claude => "Claude Code",
            Provider::Codex => "Codex",
        }
    }

    /// Who makes it: "Anthropic", "OpenAI".
    pub fn vendor(self) -> &'static str {
        match self {
            Provider::Claude => "Anthropic",
            Provider::Codex => "OpenAI",
        }
    }

    /// One line about the agent, for the settings.
    pub fn about(self) -> &'static str {
        match self {
            Provider::Claude => "Anthropic's Claude Code CLI, with your Claude subscription or an API key.",
            Provider::Codex => "OpenAI's Codex CLI, with your ChatGPT account. Install it, or use the copy in the ChatGPT app.",
        }
    }

    /// How to sign the CLI in, once.
    pub fn sign_in_hint(self) -> &'static str {
        match self {
            Provider::Claude => "Run claude once in a terminal and use /login.",
            Provider::Codex => "Run codex login once in a terminal.",
        }
    }

    /// What its permission modes are called in the settings: "Permissions", "Sandbox".
    pub fn permission_title(self) -> &'static str {
        match self {
            Provider::Claude => "Permissions",
            Provider::Codex => "Sandbox",
        }
    }

    /// One line about its permission modes.
    pub fn permission_about(self) -> &'static str {
        match self {
            Provider::Claude => "What Claude may do without asking first.",
            Provider::Codex => "Where Codex may write and run commands.",
        }
    }

    /// One line about its effort levels.
    pub fn effort_about(self) -> &'static str {
        match self {
            Provider::Claude => "How hard Claude thinks before answering.",
            Provider::Codex => "How long Codex reasons before answering.",
        }
    }

    /// The permission mode a session runs with when nothing (valid) was chosen.
    pub fn default_permission_mode(self) -> &'static str {
        match self {
            Provider::Claude => crate::claude::DEFAULT_PERMISSION_MODE,
            Provider::Codex => crate::codex::DEFAULT_SANDBOX,
        }
    }

    /// Whether `mode` is one of this provider's permission modes.
    pub fn knows_permission_mode(self, mode: &str) -> bool {
        permission_modes_for(self).iter().any(|choice| choice.id == mode)
    }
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
    /// conversation's own calls. Both `None` for Codex.
    ///
    /// [`ToolResult`]: ClaudeEvent::ToolResult
    ToolUse { name: String, summary: String, id: Option<String>, parent: Option<String> },
    /// Claude asked whether it may use a tool and is waiting for an answer (the CLI's
    /// `can_use_tool` control request; see the "Permissions" section of the `claude` module
    /// docs). Answer with [`ClaudeSession::respond_permission`]. `summary` is built the same way
    /// as [`ToolUse`]'s; `input` is the tool's raw input, sent back unchanged on allow. Only sent
    /// for Claude Code: Codex always runs non-interactively (`approval_policy="never"`, see the
    /// `codex` module docs) and never asks.
    PermissionRequest { request_id: String, tool_name: String, summary: String, input: Value },
    /// Claude asks the user questions (its `AskUserQuestion` tool, which arrives as a
    /// `can_use_tool` request like [`PermissionRequest`](ClaudeEvent::PermissionRequest)) and
    /// waits for the answers. Answer with [`ClaudeSession::answer_questions`]; `input` is the
    /// tool's raw input, sent back with the answers. `questions` is never empty. Only sent for
    /// Claude Code.
    Questions { request_id: String, questions: Vec<Question>, input: Value },
    /// A tool call finished. `ok` false: it failed or was not allowed. `server_url`:
    /// a local address its output announces a server on ("Local: http://localhost:5173/", see
    /// [`crate::dev_server::announced_url`]); only meaningful for tools that show a command's
    /// output ([`crate::dev_server::shows_command_output`]). `reason`: one line of why it failed,
    /// when `ok` is false and the CLI said why (its `tool_result`'s own text, not a permission
    /// denial, which is reported separately through [`Done`](ClaudeEvent::Done)'s
    /// `denied_tools`); `None` when it succeeded or said nothing. Always `None` for Codex, which
    /// does not carry this text through yet. `id`: the [`ToolUse`]'s `id` it answers; `None`
    /// for Codex, whose results answer the latest calls in order.
    ///
    /// [`ToolUse`]: ClaudeEvent::ToolUse
    ToolResult { ok: bool, server_url: Option<String>, reason: Option<String>, id: Option<String> },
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
    /// `rate_limit_event`). Only sent when it names at least one window.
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
    /// [`AgentEnded`](ClaudeEvent::AgentEnded) of the same `task_id`. Only sent by Claude Code.
    CommandStarted { task_id: String, description: String },
    /// What a running subagent does now (`system`/`task_progress`): `activity` is the step it
    /// is on ("Pause for 4 seconds"), `tool_uses` and `tokens` its totals so far. A `task_id`
    /// that was never started (a shell of a subagent) is to be ignored.
    AgentProgress { task_id: String, activity: Option<String>, tool_uses: Option<u64>, tokens: Option<u64> },
    /// A subagent or background command finished (`system`/`task_notification`). Also sent for
    /// other tasks: ignore a `task_id` no `AgentStarted` or `CommandStarted` named.
    AgentEnded { task_id: String, outcome: AgentOutcome },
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
    /// The CLI's name: `five_hour`, `seven_day`, or another one (e.g. `seven_day_opus`).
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
    /// `--model`: an alias or full model name, see [`claude_models`]. `None` is the CLI's default.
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
            hint: "Edits files in the ticket's repos; commands run in a sandbox",
        },
        PermissionChoice { id: "read-only", label: "Read only", hint: "Reads and answers, changes nothing" },
        PermissionChoice {
            id: crate::codex::FULL_ACCESS_MODE,
            label: "Full access",
            hint: "No sandbox: runs any command, anywhere, including the network",
        },
    ]
}

/// The permission modes of `provider`'s sessions.
pub fn permission_modes_for(provider: Provider) -> Vec<PermissionChoice> {
    match provider {
        Provider::Claude => claude_permission_modes(),
        Provider::Codex => codex_permission_modes(),
    }
}

/// *instant*. True for the modes that run every tool without asking or sandbox
/// (`bypassPermissions`, Codex's `danger-full-access`).
pub fn is_full_access(mode: &str) -> bool {
    crate::claude::permission_mode_arg(Some(mode)) == crate::claude::FULL_ACCESS_MODE
        || mode.trim() == crate::codex::FULL_ACCESS_MODE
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
        Provider::Claude => claude_efforts(),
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
    Image { media_type: String, data: Vec<u8>, name: String },
}

/// The [`Attachment`] for a file the user picked or dropped: an `Image` for `.png`, `.jpg`,
/// `.jpeg`, `.gif` and `.webp` (reads the bytes now), a `File` for anything else. Errors when the
/// path is not a readable file or the image is over 5 MB.
pub fn attachment_from_path(path: &Path) -> Result<Attachment, String> {
    crate::claude::attachment_from_path(path)
}

/// One entry of the model picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    /// The value for [`ClaudeOptions::model`] / [`ClaudeSession::set_model`]; `None` is "Default".
    pub id: Option<String>,
    /// What to show.
    pub label: String,
}

/// The models offered in the picker: "Default" (no `--model`, the CLI's own setting) and the
/// aliases for the latest model of each family. `fable`, `opus` and `sonnet` are named by
/// `claude --help` (v2.1.351); `haiku` is not in the help text but occurs as a model setting in
/// that CLI's own messages. A full model name can be passed as well; it is not listed here.
pub fn claude_models() -> Vec<ModelChoice> {
    let alias = |id: &str, label: &str| ModelChoice { id: Some(id.to_string()), label: label.to_string() };
    vec![
        ModelChoice { id: None, label: "Default".to_string() },
        alias("fable", "Fable"),
        alias("opus", "Opus"),
        alias("sonnet", "Sonnet"),
        alias("haiku", "Haiku"),
    ]
}

/// The models offered for `provider`'s sessions: "Default" first. For Codex these are the
/// models the CLI lists for the signed-in account, read from its model cache (a small file;
/// only "Default" when it can not be read).
pub fn models_for(provider: Provider) -> Vec<ModelChoice> {
    match provider {
        Provider::Claude => claude_models(),
        Provider::Codex => std::iter::once(ModelChoice { id: None, label: "Default".to_string() })
            .chain(crate::codex::listed_models().into_iter().map(|(id, label)| ModelChoice { id: Some(id), label }))
            .collect(),
    }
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
}

/// Calls the same method on whichever session runs.
macro_rules! both {
    ($self:ident, $session:ident => $call:expr) => {
        match &$self.inner {
            SessionInner::Claude($session) => $call,
            SessionInner::Codex($session) => $call,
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
            Provider::Claude => SessionInner::Claude(crate::claude::Session::start(cwd, options, on_event)?),
            Provider::Codex => SessionInner::Codex(crate::codex::Session::start(cwd, options, on_event)?),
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
        both!(self, session => session.send(prompt, attachments))
    }

    /// Interrupts the current turn (a `Done { ok: false, .. }` follows, within about 5 seconds)
    /// or does nothing when idle. Returns at once.
    pub fn stop(&self) {
        both!(self, session => session.stop())
    }

    /// Chooses the model for the following turns; `None` is the CLI's default. Returns at once.
    /// The switch happens on the next [`ClaudeSession::send`] made while no turn runs: the CLI is
    /// restarted with `--resume` and the new `--model`, so the conversation continues. The session
    /// id stays the same.
    pub fn set_model(&self, model: Option<String>) {
        both!(self, session => session.set_model(model))
    }

    /// The model chosen with `start` or `set_model`; `None` is the CLI's default.
    pub fn model(&self) -> Option<String> {
        both!(self, session => session.model())
    }

    /// Chooses the effort for the following turns; `None` is the CLI's default. Returns at once.
    /// Like [`ClaudeSession::set_model`], the CLI restarts with `--resume` and the new `--effort`
    /// on the next send made while no turn runs.
    pub fn set_effort(&self, effort: Option<String>) {
        both!(self, session => session.set_effort(effort))
    }

    /// The effort chosen with `start` or `set_effort`; `None` is the CLI's default.
    pub fn effort(&self) -> Option<String> {
        both!(self, session => session.effort())
    }

    /// Chooses the permission mode (one of [`claude_permission_modes`]) for the following turns.
    /// Returns at once. Like [`ClaudeSession::set_model`], the CLI restarts with `--resume` and
    /// the new `--permission-mode` on the next send made while no turn runs.
    pub fn set_permission_mode(&self, mode: Option<String>) {
        both!(self, session => session.set_permission_mode(mode))
    }

    /// The permission mode the following turns run with.
    pub fn permission_mode(&self) -> String {
        both!(self, session => session.permission_mode())
    }

    /// Answers a [`ClaudeEvent::PermissionRequest`]: `allow` lets the call run, with `input` sent
    /// back unchanged; otherwise Claude is told the user did not allow it. Returns at once; does
    /// nothing if the process has since exited or restarted (the request is then never answered).
    /// A no-op for Codex, which never sends a `PermissionRequest`.
    pub fn respond_permission(&self, request_id: &str, allow: bool, input: &Value) {
        both!(self, session => session.respond_permission(request_id, allow, input))
    }

    /// Answers a [`ClaudeEvent::Questions`]: `Some(answers)` gives Claude one answer per
    /// question, keyed by the question's text (several picks joined with ", ", or the user's own
    /// words); `None` tells it the user did not answer. Returns at once; like
    /// [`respond_permission`](Self::respond_permission) it does nothing if the process is gone.
    /// A no-op for Codex, which never asks.
    pub fn answer_questions(&self, request_id: &str, input: &Value, answers: Option<&[(String, String)]>) {
        both!(self, session => session.answer_questions(request_id, input, answers))
    }

    /// True when the CLI process has exited by itself (it crashed, or quit): `send` would fail
    /// and no `Done` will come. Start a new session with `resume`. Always false for Codex, which
    /// runs a process per turn and ends every turn with `Done`. Returns at once. Already
    /// correct while the `Error` event that reports the exit is handled.
    pub fn has_exited(&self) -> bool {
        both!(self, session => session.has_exited())
    }

    /// Which CLI this conversation runs on.
    pub fn provider(&self) -> Provider {
        match self.inner {
            SessionInner::Claude(_) => Provider::Claude,
            SessionInner::Codex(_) => Provider::Codex,
        }
    }

    /// The session id, for [`ClaudeOptions::resume`] next time. `None` until it is known: for a
    /// new conversation it arrives asynchronously (see [`ClaudeEvent::SessionStarted`]).
    pub fn session_id(&self) -> Option<String> {
        both!(self, session => session.session_id())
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
    /// When the transcript was last written, in seconds since 1970 (UTC).
    pub modified_unix: u64,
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
    found.sort_by(|a, b| b.modified_unix.cmp(&a.modified_unix).then_with(|| a.id.cmp(&b.id)));
    found
}

/// One step of a stored conversation, see [`load_past_transcript`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptItem {
    /// A prompt the user sent.
    User(String),
    /// A text block of Claude's answer (Markdown).
    Assistant(String),
    /// A tool call, as in [`ClaudeEvent::ToolUse`]; `ok` false when its result was an error.
    Tool { name: String, summary: String, ok: bool },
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
    }
}

pub use crate::sound::Sound;

/// Plays a short system sound without waiting for it. Never fails: when the platform has no
/// player, nothing is heard.
pub fn play_sound(sound: Sound) {
    crate::sound::play(sound)
}

// ---------------------------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------------------------

/// One Claude conversation of a ticket, as remembered between runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionInfo {
    /// Which CLI the conversation runs on. Missing in state files from before Codex: Claude.
    pub provider: Provider,
    /// The CLI's session id; `None` for a conversation in which nothing was sent yet.
    pub id: Option<String>,
    /// What the session tab shows; empty until the UI names it (e.g. after the first prompt).
    pub title: String,
    /// The model chosen for it; `None` is the CLI's default.
    pub model: Option<String>,
    /// Claude section: the model id the CLI last reported for this conversation
    /// ([`ClaudeEvent::SessionStarted`]), so the picker can say "Default Opus 5.5" before the
    /// first reply of a restored session. `None` until the CLI named one.
    pub resolved_model: Option<String>,
    /// The effort chosen for it; `None` is the CLI's default.
    pub effort: Option<String>,
    /// The permission mode chosen for it in the composer; `None` follows the default of its
    /// provider in the settings ([`ClaudeSettings::permission_mode_for`]).
    pub permission_mode: Option<String>,
}

/// What the app remembers between runs. Stored as JSON in the OS config folder. Unknown fields
/// in the file are ignored (and dropped on the next save).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppState {
    /// Where workspaces are looked for.
    pub projects_dir: PathBuf,
    /// Ticket folders (`Ticket::dir`) of the open tabs, in tab order.
    pub open_tabs: Vec<PathBuf>,
    /// Index into `open_tabs`.
    pub active_tab: Option<usize>,
    /// The Claude conversations per ticket folder; the key is [`AppState::key`] of
    /// [`Ticket::dir`]. A state file from before there were several sessions per ticket (the
    /// value was one session id) is read as a list of one.
    #[serde(deserialize_with = "crate::state::sessions_from_any")]
    pub sessions: BTreeMap<String, Vec<SessionInfo>>,
    /// Index into the ticket's list in `sessions` of the conversation that is shown; same keys.
    /// May be missing or out of range: use [`AppState::active_session_for`].
    #[serde(deserialize_with = "crate::state::indexes_from_any")]
    pub active_session: BTreeMap<String, usize>,
    /// Settings of the Claude panel.
    pub claude: ClaudeSettings,
    /// Instructions added to every session of a workspace, on top of
    /// [`ClaudeSettings::general_instructions`); the key is [`AppState::key`] of
    /// [`Workspace::root`]. Missing: no project instructions for that workspace.
    #[serde(deserialize_with = "crate::state::lenient")]
    pub project_instructions: BTreeMap<String, String>,
    /// The Files panel is hidden.
    pub files_collapsed: bool,
    /// The Claude panel is hidden.
    pub claude_collapsed: bool,
    /// Agentic mode: the body shows only the active ticket's Claude conversation, centered, with
    /// the files panel, editor and terminal hidden. A global toggle, not per ticket.
    pub agentic_mode: bool,
    /// App settings (the gear at the bottom of the rail).
    #[serde(deserialize_with = "crate::state::lenient")]
    pub ui: UiSettings,
    /// The workspaces on the rail, as workspace folders ([`Workspace::root`]), the one opened
    /// last first. Empty in a state file from before the rail showed only opened workspaces:
    /// the UI then derives it from `open_tabs`.
    #[serde(deserialize_with = "crate::state::lenient")]
    pub rail: Vec<PathBuf>,
    /// Folders opened with "Open folder…" ([`load_folder`]), in the order they were opened.
    /// They are listed with the workspaces of the projects folder until closed from the rail.
    #[serde(deserialize_with = "crate::state::lenient")]
    pub folders: Vec<PathBuf>,
    /// The terminal panel under the files and the editor is shown.
    #[serde(deserialize_with = "crate::state::lenient")]
    pub terminal_open: bool,
    /// Height of the terminal panel in pixels; use [`AppState::terminal_height`], which
    /// keeps it in range.
    #[serde(deserialize_with = "crate::state::lenient")]
    pub terminal_height: f32,
}

/// App settings, stored in [`AppState`]. Fields missing from the file get their default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UiSettings {
    /// Font size of the code editor in pixels ([`UiSettings::MIN_FONT_SIZE`] to
    /// [`UiSettings::MAX_FONT_SIZE`]; use [`UiSettings::font_size`], which clamps).
    pub editor_font_size: f32,
    /// Zoom of the whole interface in percent: text, rows, icons and spacing
    /// ([`UiSettings::MIN_ZOOM`] to [`UiSettings::MAX_ZOOM`]; use [`UiSettings::zoom`], which clamps).
    pub ui_zoom: f32,
    /// Show a card inside the window when Claude finishes or needs the user.
    pub notify_in_app: bool,
    /// Show a notification of the operating system when the window is not active.
    pub notify_native: bool,
    /// Skip the fade and slide animations.
    pub reduce_motion: bool,
    /// Look for a newer release of Tandom at start and every few hours (see [`crate::update`]).
    pub check_updates: bool,
    /// Agentic mode ([`AppState::agentic_mode`]: just the ticket's conversation, centered, with
    /// the files panel, editor and terminal hidden) starts on. Applied only when this setting
    /// itself changes; the title bar's own toggle still freely overrides it after that, and that
    /// stays in effect across restarts.
    pub default_agentic_mode: bool,
}

impl UiSettings {
    pub const MIN_FONT_SIZE: f32 = 9.0;
    pub const MAX_FONT_SIZE: f32 = 28.0;
    pub const DEFAULT_FONT_SIZE: f32 = 13.0;
    pub const MIN_ZOOM: f32 = 80.0;
    pub const MAX_ZOOM: f32 = 200.0;
    pub const DEFAULT_ZOOM: f32 = 100.0;
    /// The steps of Zoom In and Zoom Out, in percent.
    pub const ZOOM_STEPS: [f32; 10] = [80.0, 90.0, 100.0, 110.0, 125.0, 140.0, 150.0, 165.0, 180.0, 200.0];

    /// The editor font size, within the allowed range whatever the file said.
    pub fn font_size(&self) -> f32 {
        if self.editor_font_size.is_finite() {
            self.editor_font_size.clamp(Self::MIN_FONT_SIZE, Self::MAX_FONT_SIZE)
        } else {
            Self::DEFAULT_FONT_SIZE
        }
    }

    /// The interface zoom in percent, within the allowed range whatever the file said.
    pub fn zoom(&self) -> f32 {
        if self.ui_zoom.is_finite() {
            self.ui_zoom.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM)
        } else {
            Self::DEFAULT_ZOOM
        }
    }

    /// The zoom step after the current zoom (`up`) or before it; the same zoom at the ends.
    pub fn zoom_step(&self, up: bool) -> f32 {
        let zoom = self.zoom();
        let next = if up {
            Self::ZOOM_STEPS.iter().copied().find(|&step| step > zoom + 0.01)
        } else {
            Self::ZOOM_STEPS.iter().rev().copied().find(|&step| step < zoom - 0.01)
        };
        next.unwrap_or(zoom)
    }
}

impl Default for UiSettings {
    fn default() -> Self {
        UiSettings {
            editor_font_size: Self::DEFAULT_FONT_SIZE,
            ui_zoom: Self::DEFAULT_ZOOM,
            notify_in_app: true,
            notify_native: true,
            reduce_motion: false,
            check_updates: true,
            default_agentic_mode: false,
        }
    }
}

/// How the app talks to Claude, chosen in the Claude panel's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ClaudeConnection {
    /// The Claude Code CLI's own login (the user's Claude subscription).
    #[default]
    Login,
    /// An API key from the `ANTHROPIC_API_KEY` environment variable (pay per use).
    ApiKeyEnv,
}

/// Settings of the Claude panel (the AI agents panel), stored in [`AppState`]. What a new
/// session of an agent starts with is in [`ClaudeSettings::defaults_for`]: Claude's own fields
/// stay at the top level, as before there were more agents (so older state files keep them);
/// every other agent has an entry in `agents`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClaudeSettings {
    /// The agent of new sessions.
    #[serde(deserialize_with = "crate::state::lenient")]
    pub provider: Provider,
    /// How Claude Code signs in.
    pub connection: ClaudeConnection,
    /// Claude: model for new sessions; `None` = the CLI's default.
    pub default_model: Option<String>,
    /// Claude: effort for new sessions; `None` = the CLI's default.
    pub default_effort: Option<String>,
    /// Claude: passed as `--permission-mode` for every session that has no mode of its own.
    pub permission_mode: String,
    /// The defaults of the other agents. Entries of agents this version does not know are
    /// dropped when the file is read.
    #[serde(deserialize_with = "crate::state::agents_from_any")]
    pub agents: BTreeMap<Provider, ProviderDefaults>,
    /// Play a sound when an agent finishes a turn.
    pub sound_done: bool,
    /// Play a sound when an agent needs an answer or a permission.
    pub sound_question: bool,
    /// Open a dev server an agent started (`npm run dev`, `php artisan serve`, ...) in a browser
    /// tab; see [`crate::dev_server`].
    pub open_dev_servers: bool,
    /// Appended to the system prompt of every session, every workspace, every agent (Claude:
    /// `--append-system-prompt`; Codex: prepended to the prompt text, which has no separate
    /// system-prompt channel). Empty: nothing is added.
    pub general_instructions: String,
    /// Replaces the commit-message system prompt entirely (see
    /// [`crate::commit_message::SYSTEM_PROMPT`]); empty means "use the built-in default".
    pub commit_message_instructions: String,
    /// MCP servers added from Settings, merged into every session of every agent in addition to
    /// whatever the project or the CLI's own user config already configures.
    pub mcp_servers: Vec<McpServerConfig>,
}

/// One MCP server configured from Settings. Passed to Claude via `--mcp-config` (a JSON string in
/// the standard `{"mcpServers": {name: {command, args, env}}}` shape) and to Codex via
/// `-c mcp_servers.<name>.*` overrides (unverified against a real `codex` CLI, see the `codex`
/// module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub enabled: bool,
}

/// What new sessions of one agent start with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderDefaults {
    /// Model for new sessions; `None` = the CLI's default.
    pub default_model: Option<String>,
    /// Effort for new sessions; `None` = the CLI's default.
    pub default_effort: Option<String>,
    /// The permission mode of every session that has no mode of its own; empty, or a mode the
    /// agent does not have, is its [`Provider::default_permission_mode`].
    pub permission_mode: String,
}

impl ClaudeSettings {
    /// What new sessions of `provider` start with, as stored.
    pub fn defaults_for(&self, provider: Provider) -> ProviderDefaults {
        match provider {
            Provider::Claude => ProviderDefaults {
                default_model: self.default_model.clone(),
                default_effort: self.default_effort.clone(),
                permission_mode: self.permission_mode.clone(),
            },
            other => self.agents.get(&other).cloned().unwrap_or_default(),
        }
    }

    /// Changes what new sessions of `provider` start with.
    pub fn change_defaults(&mut self, provider: Provider, change: impl FnOnce(&mut ProviderDefaults)) {
        let mut defaults = self.defaults_for(provider);
        change(&mut defaults);
        match provider {
            Provider::Claude => {
                self.default_model = defaults.default_model;
                self.default_effort = defaults.default_effort;
                self.permission_mode = defaults.permission_mode;
            }
            other => {
                self.agents.insert(other, defaults);
            }
        }
    }

    /// The model new sessions of `provider` get; `None` = the CLI's default.
    pub fn default_model_for(&self, provider: Provider) -> Option<String> {
        self.defaults_for(provider).default_model
    }

    /// The effort new sessions of `provider` get; `None` = the CLI's default.
    pub fn default_effort_for(&self, provider: Provider) -> Option<String> {
        self.defaults_for(provider).default_effort
    }

    /// The permission mode of `provider`'s sessions that have no mode of their own; the
    /// provider's own default when the stored one is not one of its modes.
    pub fn permission_mode_for(&self, provider: Provider) -> String {
        let stored = self.defaults_for(provider).permission_mode;
        if provider.knows_permission_mode(&stored) {
            stored
        } else {
            provider.default_permission_mode().to_string()
        }
    }

    /// Sets the default model of `provider`.
    pub fn set_default_model(&mut self, provider: Provider, model: Option<String>) {
        self.change_defaults(provider, |d| d.default_model = model);
    }

    /// Sets the default effort of `provider`.
    pub fn set_default_effort(&mut self, provider: Provider, effort: Option<String>) {
        self.change_defaults(provider, |d| d.default_effort = effort);
    }

    /// Sets the default permission mode of `provider`.
    pub fn set_permission_mode(&mut self, provider: Provider, mode: String) {
        self.change_defaults(provider, |d| d.permission_mode = mode);
    }
}

impl Default for ClaudeSettings {
    fn default() -> Self {
        ClaudeSettings {
            provider: Provider::Claude,
            agents: BTreeMap::new(),
            connection: ClaudeConnection::Login,
            default_model: None,
            default_effort: None,
            permission_mode: "acceptEdits".into(),
            sound_done: true,
            sound_question: false,
            open_dev_servers: true,
            general_instructions: String::new(),
            commit_message_instructions: String::new(),
            mcp_servers: Vec::new(),
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        AppState {
            projects_dir: dirs::home_dir().unwrap_or_default().join("PhpstormProjects"),
            open_tabs: Vec::new(),
            active_tab: None,
            sessions: BTreeMap::new(),
            active_session: BTreeMap::new(),
            claude: ClaudeSettings::default(),
            project_instructions: BTreeMap::new(),
            ui: UiSettings::default(),
            rail: Vec::new(),
            folders: Vec::new(),
            files_collapsed: false,
            claude_collapsed: false,
            agentic_mode: false,
            terminal_open: false,
            terminal_height: AppState::DEFAULT_TERMINAL_HEIGHT,
        }
    }
}

impl AppState {
    pub const DEFAULT_TERMINAL_HEIGHT: f32 = 260.0;
    pub const MIN_TERMINAL_HEIGHT: f32 = 100.0;
    pub const MAX_TERMINAL_HEIGHT: f32 = 2000.0;

    /// The terminal panel's height, within range whatever the file said (0 or missing gives
    /// the default).
    pub fn terminal_height(&self) -> f32 {
        if self.terminal_height.is_finite() && self.terminal_height > 0.0 {
            self.terminal_height.clamp(Self::MIN_TERMINAL_HEIGHT, Self::MAX_TERMINAL_HEIGHT)
        } else {
            Self::DEFAULT_TERMINAL_HEIGHT
        }
    }

    /// `<OS config dir>/tandom/state.json`.
    pub fn file() -> PathBuf {
        crate::state::default_file()
    }

    /// *blocking*. Moves the settings of before the rename to Tandom (`<OS config
    /// dir>/workspaces-app`) to the folder of [`AppState::file`] when that has none yet. Call
    /// once at startup, before anything reads the state.
    pub fn move_old_folder() {
        crate::state::move_old_folder()
    }

    /// Loads the state from [`AppState::file`]. A missing, unreadable or invalid file gives the
    /// default; fields missing from the file get their default value. Never fails.
    pub fn load() -> AppState {
        crate::state::load_from(&AppState::file())
    }

    /// Saves the state to [`AppState::file`], creating the folder when needed. The file is
    /// replaced in one step.
    pub fn save(&self) -> Result<(), String> {
        crate::state::save_to(self, &AppState::file())
    }

    /// The key of a ticket folder in `sessions` and `active_session`: the path as text.
    pub fn key(ticket_dir: &Path) -> String {
        ticket_dir.to_string_lossy().into_owned()
    }

    /// The remembered conversations of a ticket folder; empty when there are none.
    pub fn sessions_for(&self, ticket_dir: &Path) -> &[SessionInfo] {
        self.sessions.get(&AppState::key(ticket_dir)).map(Vec::as_slice).unwrap_or_default()
    }

    /// The index of the conversation to show for a ticket folder: the stored one when it is in
    /// range, else the first. `None` when the ticket has no conversations.
    pub fn active_session_for(&self, ticket_dir: &Path) -> Option<usize> {
        let count = self.sessions_for(ticket_dir).len();
        let stored = self.active_session.get(&AppState::key(ticket_dir)).copied().unwrap_or(0);
        (count > 0).then_some(if stored < count { stored } else { 0 })
    }

    /// The instructions added to every session of a workspace; empty when there are none.
    pub fn project_instructions_for(&self, workspace_root: &Path) -> &str {
        self.project_instructions.get(&AppState::key(workspace_root)).map(String::as_str).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(dir: &Path, args: &[&str]) {
        let r = crate::git::run(dir, args);
        assert!(r.ok(), "git {args:?}: {}", r.message());
    }

    /// A real repo with one commit on branch `main`.
    fn repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "t"]);
        git(dir, &["config", "user.email", "t@t"]);
        fs::write(dir.join("README.md"), "hi\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-q", "-m", "init"]);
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
        let refused = finish_ticket(&ticket, false, true).unwrap_err();
        assert!(refused.contains("Nothing was removed") && refused.contains("backend"), "{refused}");
        assert!(wt.join("new.txt").is_file());
        assert!(projects.join("acme-login-9-form-backend").is_symlink());
        let main = load_workspace(&root).unwrap().tickets[0].clone();
        assert!(finish_ticket(&main, true, true).is_err());
        assert!(check_before_finish(&main).is_empty());
        assert!(root.join("main/backend/README.md").is_file());

        // Ok with removed = false: a file that belongs to no repo keeps the folder
        git(wt, &["add", "."]);
        git(wt, &["commit", "-q", "-m", "work"]);
        fs::write(ticket.dir.join("NOTES.txt"), "mine\n").unwrap();
        let kinds_now: Vec<_> = check_before_finish(&ticket).iter().map(|p| p.kind).collect();
        assert_eq!(kinds_now, [ProblemKind::Unpushed, ProblemKind::Leftover]);
        let partly = finish_ticket(&ticket, false, true).unwrap();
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
        let done = finish_ticket(&ticket, false, true).unwrap();
        assert!(done.removed && done.kept.is_empty(), "{done:?}");
        assert!(!ticket.dir.exists());
        assert_eq!(load_workspace(&root).unwrap().tickets.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn sync_links_makes_missing_links_and_tidies_dangling_ones() {
        let (_tmp, projects, ws) = fixture();
        let choices = [worktree_choice("backend")];
        create_ticket(&ws, "T-1", "feature/T-1", &choices).unwrap();
        let link = |name: &str| projects.join(name);
        // created with the ticket; main never got links
        assert!(link("acme-t-1-backend").is_symlink());
        assert!(!link("acme-backend").exists());
        fs::remove_file(link("acme-t-1-backend")).unwrap();
        // a link of ours whose target is gone, one of someone else, and a name that is taken
        std::os::unix::fs::symlink("acme/OLD-1/backend", link("acme-old-1-backend")).unwrap();
        std::os::unix::fs::symlink("elsewhere/gone", link("acme-other")).unwrap();
        fs::create_dir(link("acme-frontend")).unwrap();

        let ws = load_workspace(&ws.root).unwrap();
        let warnings = sync_links(&ws);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("acme-frontend") && warnings[0].contains("already exists"), "{warnings:?}");
        assert_eq!(fs::read_link(link("acme-backend")).unwrap(), Path::new("acme/main/backend"));
        assert_eq!(fs::read_link(link("acme-t-1-backend")).unwrap(), Path::new("acme/T-1/backend"));
        // frontend is not branched in T-1: no link for it there
        assert!(!link("acme-t-1-frontend").exists());
        assert!(!link("acme-old-1-backend").is_symlink());
        assert!(link("acme-other").is_symlink() && link("acme-frontend").is_dir());

        // a second run changes nothing and repeats only the warning
        assert_eq!(sync_links(&ws), warnings);
        assert!(link("acme-backend").is_symlink());
    }

    #[test]
    fn claude_surface() {
        let models = claude_models();
        assert_eq!(models[0], ModelChoice { id: None, label: "Default".into() });
        let ids: Vec<_> = models.iter().filter_map(|m| m.id.as_deref()).collect();
        assert_eq!(ids, ["fable", "opus", "sonnet", "haiku"]);
        assert!(models.iter().all(|m| !m.label.is_empty()));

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
